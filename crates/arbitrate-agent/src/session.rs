//! Production assembly shared by the CLI and interactive hosts. No surface I/O.
use crate::{
    Agent, AgentConfig, Lane,
    agent::{ToolSession, Turn, TurnSink},
    distill::Distiller,
    fileroute::{Router, TrackerCostSink},
    hooks::{self, ProcessExecutor},
    hooksconfig::{ApproveProject, AuditLog, ProjectGate},
    memory_hook::{MemoryHook, MemoryHookOptions},
    plan_bridge::PlanBridge,
    sysprompt,
};
use arbitrate_core::{
    cache::Tracker,
    paths::{Paths, canonical_project_root, project_id},
    pricing::current_tier,
};
use arbitrate_deepseek::{OwnedFileResolver, resolve::FileUploader};
use arbitrate_state::{
    assets,
    session::{Session, SessionWriter, generate_id},
    skill::SkillSet,
    skillstats::StatsWriter,
};
use arbitrate_tools::{
    askuser, bgjob,
    cancel::CancelSignal,
    lspclient, mcpconfig,
    permission::{Policy, Preference},
    registry::Registry,
    tools::{self, SessionOptions, SessionTools, bash, plan, propose, skill, skillinstall},
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// A writer already holding the session lock, or a read-only, committed history.
pub enum Storage {
    Save(SessionWriter),
    Memory(Option<Session>),
}

pub struct SessionBuilder<'a> {
    pub paths: &'a Paths,
    cwd: PathBuf,
    pub config: AgentConfig,
    pub policy: Arc<Policy>,
    pub date: String,
    pub options: SessionOptions<'a>,
    pub approve: Option<&'a mut ApproveProject<'a>>,
    pub ask_user: Arc<askuser::Policy>,
    pub executor: Arc<dyn ProcessExecutor>,
    pub memory: MemoryHookOptions,
    pub skills: Arc<SkillSet>,
    pub project_section: String,
    pub skill_install: skillinstall::SkillInstallOptions,
    pub skill_stats: Option<(Arc<StatsWriter>, skill::EnvFn)>,
    pub bash: bash::BashOptions,
    pub fim_model: String,
}
pub struct SessionRuntime {
    pub agent: Agent,
    pub tracker: Arc<Tracker>,
    pub id: String,
    pub diagnostics: Vec<String>,
    pub tools: Arc<SessionTools>,
    pub bridge: Arc<PlanBridge>,
    pub router: Router,
    memory: Arc<MemoryHook>,
    warnings: Arc<Mutex<Vec<String>>>,
    ledger: Arc<Ledger>,
}
struct Ledger {
    state: Mutex<CommitState>,
    tracker: Arc<Tracker>,
    clock: tools::memorytool::ClockFn,
}
struct CommitState {
    writer: Option<SessionWriter>,
    turns: usize,
    calls: usize,
    failed: bool,
}
impl TurnSink for Ledger {
    fn commit(&self, turn: Turn) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if state.failed {
            return Err("session must be reopened after a failed commit".into());
        }
        // Even a partial append requires reopening the last committed prefix.
        state.failed = true;
        let now = (self.clock)();
        if let Some(w) = &mut state.writer {
            for msg in turn.messages {
                w.append_message(msg).map_err(|e| e.to_string())?;
            }
        }
        self.tracker
            .record(turn.usage, &turn.model, current_tier(now));
        if let Some(w) = &mut state.writer {
            w.update_metadata(|m| {
                *m.model = turn.model;
                *m.effort = turn.effort;
                *m.turns += 1;
                *m.tool_calls += turn.tool_calls as u64;
                *m.usage = self.tracker.cumulative();
                *m.cumulative_cost_usd = self.tracker.cumulative_cost();
                *m.plan = turn.plan;
                *m.yolo = turn.yolo;
            });
            w.save_atomic_at(now).map_err(|e| e.to_string())?;
        }
        state.turns += 1;
        state.calls += turn.tool_calls;
        state.failed = false;
        Ok(())
    }
    fn prediction(&self, text: &str) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if state.failed {
            return Err("cannot save a prediction after a failed commit".into());
        }
        if let Some(w) = &mut state.writer {
            if !w
                .session()
                .messages
                .last()
                .is_some_and(|m| m.role == "assistant" && m.tool_calls.is_empty())
            {
                return Err("prediction requires a final assistant message".into());
            }
            let previous = w.session().messages.last().unwrap().predicted_next.clone();
            w.set_last_predicted_next(text.to_owned());
            if let Err(e) = w.save_atomic_at((self.clock)()) {
                w.set_last_predicted_next(previous);
                return Err(e.to_string());
            }
        }
        Ok(())
    }
}
impl<'a> SessionBuilder<'a> {
    pub fn new(
        paths: &'a Paths,
        cwd: &Path,
        config: AgentConfig,
        pref: Preference,
        date: &str,
    ) -> Result<Self, String> {
        let cwd = canonical_project_root(cwd).map_err(|e| e.to_string())?;
        let policy = Arc::new(Policy::new(&cwd, pref).map_err(|e| e.to_string())?);
        let skill_install = skillinstall::SkillInstallOptions {
            cwd: cwd.clone(),
            user_skills_dir: paths.user_skills(),
            tarball_fetcher: None,
            git_fetcher: None,
        };
        Ok(Self {
            paths,
            cwd,
            config,
            policy,
            date: date.into(),
            options: Default::default(),
            approve: None,
            ask_user: Arc::new(askuser::Policy::new(askuser::Mode::Disabled)),
            executor: Arc::new(hooks::NativeProcessExecutor),
            memory: Default::default(),
            skills: Arc::new(SkillSet::new()),
            project_section: String::new(),
            skill_install,
            skill_stats: None,
            bash: Default::default(),
            fim_model: String::new(),
        })
    }

    pub async fn start(
        mut self,
        storage: Storage,
        cancel: &CancelSignal,
    ) -> Result<SessionRuntime, String> {
        let (mut writer, history) = match storage {
            Storage::Save(writer) => (Some(writer), None),
            Storage::Memory(history) => (None, history),
        };
        let save = writer.is_some();
        let prior = writer
            .as_ref()
            .map(SessionWriter::session)
            .or(history.as_ref());
        let id = if let Some(w) = &writer {
            w.id().to_owned()
        } else {
            generate_id().map_err(|e| e.to_string())?
        };
        let tracker = Arc::new(Tracker::new());
        let history = if let Some(s) = prior {
            if s.committed_message_count != s.messages.len() {
                return Err("resume requires a committed session prefix".into());
            }
            tracker.set_base_locked(s.usage, s.cumulative_cost_usd);
            s.messages.clone()
        } else {
            vec![]
        };
        let clock = self.memory.clock.clone();
        let cfg = &mut self.config;
        let bridge = PlanBridge::new(self.policy.clone());
        bridge.restore(plan::reconstruct_workflow(&history));
        let read_id = id.clone();
        cfg.session_id = Some(Arc::new(move || read_id.clone()));
        self.options.save = save;
        if !save {
            cfg.checkpoint = None;
        }
        self.bash.checkpoint = cfg.checkpoint.clone();
        let client = match &cfg.lane {
            Lane::DeepSeek(c) => Some(c.clone()),
            Lane::Provider(_) => None,
        };
        let uploader = client.clone().map(|c| c as Arc<dyn FileUploader>);
        let cost = Arc::new(TrackerCostSink(tracker.clone()));
        let router = Router::new(
            self.cwd.clone(),
            save.then_some(self.paths),
            uploader.clone(),
            Some(cost.clone()),
        );
        let dir = self.paths.project_assets(&self.cwd);
        let images = dir.clone();
        cfg.image_loader = Some(Arc::new(move |name| {
            assets::load_image_data_url(&images, name).map_err(|e| e.to_string())
        }));
        cfg.file_resolver = Some(Arc::new(OwnedFileResolver::new(
            Some(Arc::new(move |name| {
                assets::load_doc_bytes(&dir, name).map_err(|e| e.to_string())
            })),
            uploader,
            Some(clock.clone()),
        )));

        let gate = ProjectGate::new(self.paths, &self.cwd, save);
        let checker = hooks::BashSyntaxChecker::with_executor(self.executor.clone());
        let loaded = gate
            .load_hooks(self.approve.as_deref_mut(), &checker, Some(cancel))
            .await;
        let project = gate.load_mcp(self.approve);
        let mut diagnostics = loaded.diagnostics;
        diagnostics.extend(project.diagnostics);
        let mcp = mcpconfig::assemble(mcpconfig::load_user(self.paths), project.config);
        self.memory.save = save;
        self.memory.auto_distill &= self.options.auto_distill && client.is_some();
        if self.memory.distiller.is_none() {
            self.memory.distiller = client.clone().map(|c| Arc::new(Distiller::new(c)));
        }
        let project = self.memory.project.clone();
        let memory = Arc::new(MemoryHook::new(self.memory));
        memory.register(&mut cfg.hooks);
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let log = warnings.clone();
        let shell = hooks::ShellRunner::new(
            loaded.config,
            hooks::ShellContext {
                version: env!("CARGO_PKG_VERSION").into(),
                session_id: id.clone(),
                project_id: project_id(&self.cwd),
                cwd: self.cwd.clone(),
            },
            AuditLog::for_session(self.paths, save),
            move |s| log.lock().unwrap().push(s.to_owned()),
        )
        .with_executor(self.executor);
        Arc::new(shell).register(&mut cfg.hooks);
        let settings = cfg.think_settings.clone();
        let path_dirs = self.bash.path_dirs.clone();
        let deps = tools::BuiltinDependencies {
            ask_user: self.ask_user,
            proposal_sink: bridge.clone(),
            proposal: propose::Options {
                duplicate_checker: Some(bridge.clone()),
                progress_reporter: Some(bridge.clone()),
                artifact_writer: save.then(|| {
                    plan::artifact::Writer::new(self.paths, &self.cwd, &id, true, clock.clone())
                }),
                ..Default::default()
            },
            plan: bridge.plan.clone(),
            jobs: Arc::new(bgjob::Manager::new()),
            lsp: Arc::new(lspclient::Manager::new(&self.cwd)),
            bash: self.bash,
            skills: self.skills.clone(),
            skill_stats: self.skill_stats,
            skill_install: self.skill_install,
            memory: tools::MemoryDependencies {
                project,
                clock: clock.clone(),
                enqueue: memory.enqueue(),
            },
            deepseek: client.map(|client| tools::DeepSeekTools {
                client,
                cost: Some(cost),
                fim_model: self.fim_model,
                think_settings: Arc::new(move || settings.read().unwrap().clone()),
            }),
        };
        let mcp = tools::McpOptions {
            config: &mcp,
            cwd: &self.cwd,
            path_dirs: &path_dirs,
            process_limits: Default::default(),
            discovery: Default::default(),
        };
        let tools = Arc::new(
            tools::assemble_session(Registry::new(), deps, self.options, Some(mcp), cancel)
                .await
                .map_err(|e| e.to_string())?,
        );
        diagnostics.extend(tools.startup_diagnostics().iter().map(ToString::to_string));
        memory.set_recall_registered(tools.registry().contains("memory_recall"));
        let header = sysprompt::Header {
            cwd: self.cwd.display().to_string(),
            date: self.date,
            project_section: self.project_section,
            skill_manifest: self.skills.manifest(),
            mcp_section: tools.mcp_section().into(),
        };
        cfg.system_prompt = sysprompt::compose(
            &header,
            sysprompt::mode_label(self.policy.pref(), self.policy.workflow()),
        );
        if let Some(w) = &mut writer {
            w.update_metadata(|m| {
                *m.system_prompt = cfg.system_prompt.clone();
                *m.cwd = header.cwd;
                *m.tools = tools.registry().names();
            });
        }
        let ledger = Arc::new(Ledger {
            state: Mutex::new(CommitState {
                writer,
                turns: 0,
                calls: 0,
                failed: false,
            }),
            tracker: tracker.clone(),
            clock,
        });
        cfg.sink = Some(ledger.clone());
        cfg.tools = Some(ToolSession {
            tools: tools.clone(),
            bridge: bridge.clone(),
        });
        let resumed = !history.is_empty();
        let agent = Agent::new(self.config, history);
        let started = hooks::SessionStartEvent {
            id: id.clone(),
            model: agent.model().into(),
            cwd: self.cwd,
            resumed,
        };
        diagnostics.extend(
            agent
                .cfg
                .hooks
                .notify_session_start(&started, Some(cancel))
                .await
                .into_iter()
                .map(|w| w.message),
        );
        let session = SessionRuntime {
            agent,
            tracker,
            id,
            diagnostics,
            tools,
            bridge,
            router,
            memory,
            warnings,
            ledger,
        };
        if cancel.is_cancelled() {
            session.shutdown().await;
            return Err("session start cancelled".into());
        }
        Ok(session)
    }
}
impl SessionRuntime {
    pub async fn shutdown(self) -> Vec<String> {
        self.agent.disconnect();
        self.agent.wait_idle().await;
        let mut warnings = Vec::new();
        let event = {
            let state = self.ledger.state.lock().unwrap();
            if state.failed {
                warnings.push("session commit failed".into());
            }
            hooks::SessionEndEvent {
                id: self.id,
                turns: state.turns,
                tool_calls: state.calls,
                usage: self.tracker.cumulative(),
            }
        };
        warnings.extend(
            self.agent
                .cfg
                .hooks
                .notify_session_end(&event, None)
                .await
                .into_iter()
                .map(|w| w.message),
        );
        warnings.extend(self.memory.take_warnings());
        warnings.extend(self.agent.take_warnings().into_iter().map(|w| w.message));
        warnings.extend(self.warnings.lock().unwrap().drain(..));
        warnings.extend(self.tools.shutdown().await);
        warnings
    }
}
