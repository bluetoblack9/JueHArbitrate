use super::*;
use crate::{
    Agent, AgentConfig, Event as AgentEvent,
    agent::{ToolSession, Turn, TurnSink},
    fileroute::TrackerCostSink,
    hooks,
    hooksconfig::{self, AuditLog},
    memory_hook::{MemoryHook, MemoryHookOptions},
    plan_bridge::PlanBridge,
    sysprompt::{self, Header, SubagentRole},
};
use arbitrate_core::{paths::Paths, pricing::current_tier};
use arbitrate_state::skillstats::StatsWriter;
use arbitrate_tools::{
    askuser, bgjob,
    callbacks::CostSink,
    lspclient,
    permission::{Preference, Workflow},
    sandbox,
    spawner::RouteProvider,
    tools::{self, SessionOptions, SkillSetSlot, bash, propose, skill, skillinstall},
};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone)]
pub(crate) struct LiveLane {
    pub lane: Lane,
    pub model: String,
    pub effort: String,
}
impl From<&AgentConfig> for LiveLane {
    fn from(c: &AgentConfig) -> Self {
        Self {
            lane: c.lane.clone(),
            model: c.model.clone(),
            effort: c.effort.clone(),
        }
    }
}

/// Immutable, authorized inputs only. No references back to the parent runtime.
pub(crate) struct Production {
    pub live: Arc<RwLock<LiveLane>>,
    pub routes: Routes,
    pub max_turns: i64,
    pub max_tokens: i64,
    pub date: String,
    pub project: String,
    pub project_id: String,
    pub paths: Paths,
    pub skills: SkillSetSlot,
    pub skill_stats: Option<(Arc<StatsWriter>, skill::EnvFn)>,
    pub skill_install: skillinstall::SkillInstallOptions,
    pub memory: MemoryHookOptions,
    pub hooks: hooks::Registry,
    pub shell: hooksconfig::Config,
    pub executor: Arc<dyn hooks::ProcessExecutor>,
    pub bash: bash::BashOptions,
    pub options: SessionOptions<'static>,
    pub search: Option<Arc<arbitrate_deepseek::Client>>,
    pub fim_model: String,
    pub worktrees: Option<Arc<worktree::Manager>>,
    pub autopilot: bool,
}

struct ChildSink {
    tracker: Arc<Tracker>,
    clock: ClockFn,
    timeout: AtomicBool,
}
impl TurnSink for ChildSink {
    fn commit(&self, turn: Turn) -> Result<(), String> {
        self.tracker
            .record(turn.usage, &turn.model, current_tier((self.clock)()));
        Ok(())
    }
    fn timed_out(&self) {
        self.timeout.store(true, Ordering::Relaxed);
    }
}

// No child may send an interactive proposal to the parent or change its workflow.
struct NoApproval;
impl propose::Sink for NoApproval {
    fn approved(&self, _: &[String], _: bool) {}
    fn adjust_requested(&self, _: &str) {}
    fn cancelled(&self) {}
}

impl Runner for Production {
    fn autopilot_enabled(&self) -> bool {
        self.autopilot
    }

    fn run(self: Arc<Self>, job: Job) -> Pin<Box<dyn Future<Output = Outcome> + Send>> {
        Box::pin(async move {
            if self.autopilot != job.autopilot {
                return Outcome::error(
                    "child job does not match the configured subagent lane".into(),
                );
            }
            if job.cancel.is_cancelled() {
                return Outcome {
                    result: Err(Failure::Canceled),
                    warnings: vec![],
                    safe_to_clean: true,
                };
            }
            match self.execute(job).await {
                Ok(outcome) => outcome,
                Err(e) => Outcome::error(e),
            }
        })
    }
}

const AUTOPILOT_EXCLUDED: &[&str] = &[
    "enter_worktree",
    "exit_worktree",
    "skill_fetch",
    "skill_commit",
    "memory_remember",
    "memory_amend",
    "memory_archive",
    "memory_observe",
    "schedule_wakeup",
];

fn child_bash_options(
    mut options: bash::BashOptions,
    cwd: &std::path::Path,
    autopilot: bool,
) -> Result<bash::BashOptions, String> {
    options.checkpoint = None;
    if autopilot {
        let path = cwd
            .to_str()
            .ok_or("unrepresentable worktree for the shell sandbox")?;
        options.sandbox = Some(sandbox::Options {
            writable_dirs: vec![path.to_owned()],
            allow_network: !cfg!(target_os = "macos"),
        });
        let guard = crate::autopilot::guard::command_guard();
        options.command_guard = Some(match options.command_guard.take() {
            Some(previous) => {
                Arc::new(move |command: &str| guard(command).or_else(|| previous(command)))
            }
            None => guard,
        });
    }
    Ok(options)
}

impl Production {
    fn config(&self, job: &Job) -> Result<AgentConfig, String> {
        let LiveLane {
            mut lane,
            mut model,
            effort,
        } = self.live.read().unwrap().clone();
        if let Some(route) = job.template.route {
            lane=match route.provider {
                RouteProvider::DeepSeek=>self.routes.deepseek.clone(),
                RouteProvider::Glm=>self.routes.glm.clone(),
                RouteProvider::OpenCode=>self.routes.opencode.clone(),
            }.ok_or_else(||format!("provider {:?} has no configured API key or valid endpoint — set its env var / config entry, or omit provider to inherit the parent lane",route.provider.as_str()))?;
            model = route.model.to_owned();
        }
        let mut cfg = AgentConfig::new(lane, model);
        cfg.effort = effort;
        cfg.suggest = false;
        cfg.max_tokens = self.max_tokens;
        cfg.max_turns = self.max_turns;
        let id = job.id.clone();
        cfg.session_id = Some(Arc::new(move || id.clone()));
        cfg.hooks = self.hooks.clone();
        Ok(cfg)
    }

    async fn execute(&self, job: Job) -> Result<Outcome, String> {
        let mut cfg = self.config(&job)?;
        let cwd = job.policy.cwd();
        let bash = child_bash_options(self.bash.clone(), &cwd, job.autopilot)?;
        let mut tool_names = job.template.tool_names.clone();
        if job.autopilot {
            tool_names.retain(|name| !AUTOPILOT_EXCLUDED.contains(&name.as_str()));
        }
        let skills = self.skills.read().unwrap().clone();
        let header = Header {
            cwd: cwd.display().to_string(),
            date: self.date.clone(),
            project_section: self.project.clone(),
            skill_manifest: skills.manifest(),
            mcp_section: job.tools.mcp_section().into(),
        };
        cfg.system_prompt = sysprompt::compose_subagent(
            &header,
            &SubagentRole {
                description: job.request.description.clone(),
                extra: job.template.body.clone(),
            },
        );
        let mut memory_options = self.memory.clone();
        memory_options.auto_distill &= tool_names.iter().any(|s| s == "memory_observe");
        memory_options.observe_results = None;
        let memory = Arc::new(MemoryHook::new(memory_options));
        memory.register(&mut cfg.hooks);
        let logs = Arc::new(Mutex::new(Vec::new()));
        let log = logs.clone();
        let shell = hooks::ShellRunner::new(
            self.shell.clone(),
            hooks::ShellContext {
                version: env!("CARGO_PKG_VERSION").into(),
                session_id: job.id.clone(),
                project_id: self.project_id.clone(),
                cwd: cwd.clone(),
            },
            AuditLog::for_session(&self.paths, true),
            move |e| log.lock().unwrap().push(e.to_owned()),
        )
        .with_executor(self.executor.clone());
        Arc::new(shell).register(&mut cfg.hooks);
        let sink = Arc::new(ChildSink {
            tracker: job.tracker.clone(),
            clock: self.memory.clock.clone(),
            timeout: AtomicBool::new(false),
        });
        cfg.sink = Some(sink.clone());
        let bridge = PlanBridge::new(job.policy.clone());
        let settings = cfg.think_settings.clone();
        let cost: Arc<dyn CostSink> = Arc::new(TrackerCostSink(job.tracker.clone()));
        let deepseek = match &cfg.lane {
            Lane::DeepSeek(client) => Some(tools::DeepSeekTools {
                client: client.clone(),
                cost: Some(cost.clone()),
                fim_model: self.fim_model.clone(),
                think_settings: Arc::new(move || settings.read().unwrap().clone()),
            }),
            _ => None,
        };
        let skill_stats = self.skill_stats.as_ref().map(|(writer, env)| {
            let id = job.id.clone();
            let model = cfg.model.clone();
            let env = env.clone();
            let callback: skill::EnvFn = Arc::new(move || {
                let mut e = env();
                e.session_id = id.clone();
                e.model = model.clone();
                e
            });
            (writer.clone(), callback)
        });
        let deps = tools::BuiltinDependencies {
            worktrees: self.worktrees.clone(),
            ask_user: Arc::new(askuser::Policy::new(askuser::Mode::Disabled)),
            proposal_sink: Arc::new(NoApproval),
            proposal: Default::default(),
            plan: bridge.plan.clone(),
            jobs: Arc::new(bgjob::Manager::new()),
            lsp: Arc::new(lspclient::Manager::new(&cwd)),
            bash,
            skills,
            skill_stats,
            skill_install: skillinstall::SkillInstallOptions {
                cwd,
                ..self.skill_install.clone()
            },
            memory: tools::MemoryDependencies {
                project: self.memory.project.clone(),
                clock: self.memory.clock.clone(),
                enqueue: memory.enqueue(),
            },
            deepseek,
        };
        let search = self.search.clone().map(|client| (client, cost));
        let tools = Arc::new(
            tools::assemble_child(&job.tools, &tool_names, deps, self.options.clone(), search)
                .map_err(|e| e.to_string())?,
        );
        memory.set_recall_registered(tools.registry().contains("memory_recall"));
        if tools.registry().contains("memory_observe") {
            memory.start_child();
        }
        cfg.tools = Some(ToolSession {
            tools: tools.clone(),
            bridge,
        });
        let initial_history = job.initial_history.clone();
        let agent = Agent::new(cfg, initial_history);
        let result = drive(&agent, &job, &sink).await;
        let mut warnings = tools.shutdown().await;
        let safe_to_clean = warnings.is_empty();
        memory.session_end().await;
        warnings.extend(memory.take_warnings());
        warnings.extend(agent.take_warnings().into_iter().map(|w| w.message));
        warnings.extend(logs.lock().unwrap().drain(..));
        Ok(Outcome {
            result,
            warnings,
            safe_to_clean,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn unattended_shell_uses_each_checkout_and_preserves_existing_guard() {
        let options = bash::BashOptions {
            env_passthrough: vec!["KEEP_THIS".into()],
            command_guard: Some(Arc::new(|command| {
                (command == "deny-me").then(|| "existing guard".into())
            })),
            ..Default::default()
        };
        for checkout in ["first", "second"] {
            let child = child_bash_options(options.clone(), Path::new(checkout), true).unwrap();
            assert_eq!(child.env_passthrough, ["KEEP_THIS"]);
            let confinement = child.sandbox.unwrap();
            assert_eq!(confinement.writable_dirs, [checkout]);
            #[cfg(target_os = "macos")]
            assert!(!confinement.allow_network);
            #[cfg(target_os = "linux")]
            assert!(confinement.allow_network);
            let guard = child.command_guard.unwrap();
            assert_eq!(guard("deny-me").as_deref(), Some("existing guard"));
            assert!(guard("git push").is_some());
        }
        let ordinary = child_bash_options(options, Path::new("ordinary"), false).unwrap();
        assert!(ordinary.sandbox.is_none());
        assert!(ordinary.command_guard.unwrap()("git push").is_none());
    }
}

async fn drive(agent: &Agent, job: &Job, sink: &ChildSink) -> Result<RunResult, Failure> {
    let prior_len = agent.messages().len();
    let mut events = agent
        .prompt(&job.request.prompt, job.cancel.clone())
        .map_err(Failure::Error)?;
    let mut error = None;
    let mut terminal = None;
    while let Some(event) = events.recv().await {
        match event {
            AgentEvent::ErrorEvent { err } => error = Some(err),
            AgentEvent::AgentEnd {
                turns,
                tool_calls,
                usage,
            } => terminal = Some((turns, tool_calls, usage)),
            _ => {}
        }
    }
    agent.wait_idle().await;
    if job.cancel.is_cancelled() {
        return Err(Failure::Canceled);
    }
    if sink.timeout.load(Ordering::Relaxed) {
        return Err(Failure::Timeout);
    }
    if let Some(err) = error {
        return Err(Failure::Error(err));
    }
    let (turns, tool_calls, usage) =
        terminal.ok_or_else(|| Failure::Error("child stream closed without AgentEnd".into()))?;
    let messages = agent.messages();
    let new_messages = messages.get(prior_len..).unwrap_or(&[]);
    let summary = new_messages
        .iter()
        .rev()
        .find(|m| m.role == "assistant" && m.tool_calls.is_empty())
        .map(|m| m.content.clone())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Failure::Error("child produced no terminal assistant message".into()))?;
    let session = Session {
        schema_version: arbitrate_state::session::SCHEMA_VERSION,
        id: job.id.clone(),
        created_at: job.started,
        updated_at: job.started,
        model: agent.model().into(),
        effort: agent.effort().into(),
        yolo: job.policy.pref() == Preference::Yolo,
        plan: job.policy.workflow() != Workflow::None,
        goal: String::new(),
        cwd: job.policy.cwd().display().to_string(),
        system_prompt: agent.cfg.system_prompt.clone(),
        turns: turns as u64,
        tool_calls: tool_calls as u64,
        usage,
        cumulative_cost_usd: job.tracker.cumulative_cost(),
        committed_message_count: messages.len(),
        parent_id: String::new(),
        tools: agent.cfg.tools.as_ref().unwrap().tools.registry().names(),
        messages,
    };
    Ok(RunResult { summary, session })
}
