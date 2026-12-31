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
    skilldistill::{self, AutoHook, AutoOptions},
    suggester::Predictor,
    sysprompt,
};
use arbitrate_core::{
    cache::Tracker,
    paths::{Paths, canonical_project_root, project_id},
    pricing::{self, current_tier},
    types::{Message, Usage},
};
use arbitrate_deepseek::{OwnedFileResolver, resolve::FileUploader};
use arbitrate_state::{
    assets,
    checkpoint::CheckpointManager,
    memory::ProjectMemory,
    session::{
        SCHEMA_VERSION, Session, SessionError, SessionLockProbe, SessionWriter, Store, generate_id,
        generate_id_at,
    },
    skill::{self as state_skill, SkillSet},
    skillmgr::DraftStore,
    skillstats::StatsWriter,
};
use arbitrate_tools::{
    askuser, bgjob,
    cancel::CancelSignal,
    lspclient, mcpconfig, mcptool,
    permission::{Policy, Preference, Workflow},
    registry::Registry,
    routines::store::Store as RoutineStore,
    tools::{
        self, CheckpointSlot, DynamicSessionSlots, SessionOptions, SessionToolError, SessionTools,
        SkillSetSlot, bash, plan, propose, skill, skillinstall,
    },
};
use std::{
    collections::BTreeSet,
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

/// A new managed session, an existing locked writer, or in-memory history.
pub enum Storage {
    Create { store: Store, session: Session },
    Save(SessionWriter),
    Memory(Option<Session>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStartError {
    UnknownTools(String),
    Cancelled,
    Other(String),
}

impl fmt::Display for SessionStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTools(message) | Self::Other(message) => f.write_str(message),
            Self::Cancelled => f.write_str("session start cancelled"),
        }
    }
}

impl std::error::Error for SessionStartError {}

impl From<SessionToolError> for SessionStartError {
    fn from(error: SessionToolError) -> Self {
        match error {
            SessionToolError::UnknownTools { .. } => Self::UnknownTools(error.to_string()),
            SessionToolError::Discovery(mcptool::DiscoveryError::Cancelled) => Self::Cancelled,
            _ => Self::Other(error.to_string()),
        }
    }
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
    pub explicit_plan: bool,
    pub routes: crate::subagent::Routes,
    pub max_subagents: usize,
    /// Restrict descendants to their assigned worktree.
    pub autopilot: bool,
    /// Keep transient unattended permissions out of saved sessions.
    pub persisted_yolo: Option<bool>,
    /// Publish new RPC sessions at their first successful turn and skip truncated turns.
    pub defer_rpc_commits: bool,
    benchmark: bool,
    pub parent_command_guard: Option<bash::CommandGuard>,
    pub on_subagent_diagnostic: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub on_subagent_wake: Option<Arc<dyn Fn() + Send + Sync>>,
}
/// Token binding an asynchronous operation (prediction or compaction) to a specific
/// active session ID and turn version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredictionToken {
    pub session_id: String,
    pub turn_version: u64,
}

/// Owned history snapshot and detached [`Predictor`] for lock-free background suggestions.
pub struct PredictionSnapshot {
    pub token: PredictionToken,
    pub history: Vec<Message>,
    pub predictor: Predictor,
}

/// Handles for an interactive distillation, owned independently of the session lock.
pub struct ManualDistill {
    pub memory: Arc<ProjectMemory>,
    pub memory_distiller: Arc<Distiller>,
    pub skill: Option<ManualSkillDistill>,
    pub clock: tools::memorytool::ClockFn,
}

#[derive(Clone)]
pub struct ManualSkillDistill {
    pub distiller: Arc<skilldistill::Distiller>,
    pub drafts: Arc<DraftStore>,
}

/// Outcome of [`SessionRuntime::compact_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactOutcome {
    pub snapshot_id: Option<String>,
    pub active_id: String,
    pub diagnostics: Vec<String>,
}

/// Outcome of [`SessionRuntime::fork_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkOutcome {
    pub parent_id: String,
    pub active_id: String,
    pub diagnostics: Vec<String>,
}

/// Loader callback used to hot-reload skills during [`SessionRuntime::reset_for_new`].
pub type SkillReloader = Box<dyn FnOnce() -> Result<Arc<SkillSet>, String> + Send>;

/// Outcome of [`SessionRuntime::reset_for_new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionOutcome {
    pub previous_id: String,
    pub active_id: String,
    pub diagnostics: Vec<String>,
}

/// Serializes interactive session changes. Always await a switch or prediction write to
/// completion, including during shutdown. Request cancellation through `CancelSignal`:
/// dropping the future cannot stop an in-flight blocking write or finish its handoff.
pub struct SessionRuntime {
    initial_counts: (usize, usize),
    pub agent: Agent,
    pub tracker: Arc<Tracker>,
    pub id: String,
    pub diagnostics: Vec<String>,
    pub tools: Arc<SessionTools>,
    pub worktrees: Option<Arc<arbitrate_tools::worktree::Manager>>,
    pub subagents: Option<Arc<crate::subagent::Manager>>,
    pub agent_templates: arbitrate_tools::spawner::Templates,
    pub bridge: Arc<PlanBridge>,
    pub router: Router,
    memory: Arc<MemoryHook>,
    auto_dream: Option<Arc<crate::dream_auto::AutoDream>>,
    skill_distill: Option<Arc<AutoHook>>,
    manual_memory_distiller: Option<Arc<Distiller>>,
    manual_skill_distill: Option<ManualSkillDistill>,
    memory_project: Option<Arc<ProjectMemory>>,
    policy: Arc<Policy>,
    user_skills_dir: PathBuf,
    cwd: PathBuf,
    date: String,
    project_section: String,
    store: Option<Store>,
    active_id: Arc<RwLock<String>>,
    checkpoint_slot: CheckpointSlot,
    skills_slot: SkillSetSlot,
    warnings: Arc<Mutex<Vec<String>>>,
    ledger: Arc<Ledger>,
}
/// A detached handle lets the UI serialize header writes without blocking rendering.
#[derive(Clone)]
pub struct GoalHandle(Arc<Ledger>);

impl GoalHandle {
    /// A condition can remain on disk even when no judge is available.
    pub fn set_active(&self, active: bool) {
        self.0.goal_active.store(active, Ordering::Release);
    }

    pub async fn set(&self, session_id: &str, condition: String) -> Result<(), String> {
        let ledger = self.0.clone();
        let id = session_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut state = ledger.state.lock().unwrap();
            if state.session_id.as_ref() != Some(&id) {
                return Err("goal: session changed or closed".into());
            }
            if state.failed {
                return Err("session must be reopened after a failed commit".into());
            }
            if let Some(writer) = &mut state.writer {
                let session = writer.session();
                if session.committed_message_count != session.messages.len() {
                    return Err("goal: session has uncommitted messages".into());
                }
                let previous = session.goal.clone();
                writer.update_metadata(|m| m.goal.clone_from(&condition));
                if let Err(error) = writer.save_atomic_at((ledger.clock)()) {
                    writer.update_metadata(|m| *m.goal = previous);
                    return Err(error.to_string());
                }
            }
            *ledger.goal.write().unwrap() = condition;
            Ok(())
        })
        .await
        .map_err(|e| format!("goal save task failed: {e}"))?
    }
}

impl SessionRuntime {
    pub fn goal(&self) -> String {
        self.ledger.goal.read().unwrap().clone()
    }

    pub fn goal_handle(&self) -> GoalHandle {
        GoalHandle(self.ledger.clone())
    }

    pub fn goal_judge(&self) -> Option<crate::goal::DeepSeekJudge> {
        match &self.agent.cfg.lane {
            Lane::DeepSeek(client) => Some(crate::goal::DeepSeekJudge::new(
                client.clone(),
                self.agent.model().to_owned(),
            )),
            Lane::Provider(_) => None,
        }
    }
}

struct Ledger {
    defer_rpc_commits: bool,
    goal: RwLock<String>,
    goal_active: AtomicBool,
    persisted_yolo: Option<bool>,
    state: Mutex<CommitState>,
    tracker: Arc<Tracker>,
    clock: tools::memorytool::ClockFn,
}
impl Ledger {
    fn is_failed(&self) -> bool {
        self.state.lock().unwrap().failed
    }

    fn has_writer(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.writer.is_some() || state.pending.is_some()
    }
}
struct BenchmarkUsage {
    last: Usage,
    fifth: Option<Usage>,
}
struct CommitState {
    benchmark: Option<BenchmarkUsage>,
    pending: Option<(Store, Session)>,
    session_id: Option<String>,
    writer: Option<SessionWriter>,
    turns: usize,
    calls: usize,
    failed: bool,
}
impl TurnSink for Ledger {
    fn check_tool_dispatch(&self) -> Result<(), String> {
        if !self.defer_rpc_commits {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap();
        let Some((store, session)) = &state.pending else {
            return Ok(());
        };
        // Preflight only. create_committed_at still checks under the exclusive
        // lock before publishing, including conflicts that arise during a tool.
        let id = &session.id;
        let error = match store.probe_session_lock(id) {
            SessionLockProbe::Alive => SessionError::Locked { id: id.clone() }.to_string(),
            SessionLockProbe::Error(err) => err.to_string(),
            SessionLockProbe::Inactive => {
                match store.dir().join(format!("{id}.jsonl")).try_exists() {
                    Ok(false) => return Ok(()),
                    Ok(true) => SessionError::AlreadyExists { id: id.clone() }.to_string(),
                    Err(err) => err.to_string(),
                }
            }
        };
        state.failed = true;
        Err(error)
    }

    fn skip_truncated(&self) -> bool {
        self.defer_rpc_commits
    }

    fn goal_active(&self) -> bool {
        self.goal_active.load(Ordering::Acquire)
    }

    fn commit(&self, turn: Turn) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if state.failed {
            return Err("session must be reopened after a failed commit".into());
        }
        // Even a partial append requires reopening the last committed prefix.
        state.failed = true;
        let now = (self.clock)();
        let mut pending = state.pending.take();
        if let Some((_, session)) = &mut pending {
            session.messages = turn.messages;
        } else if let Some(w) = &mut state.writer {
            for msg in turn.messages {
                w.append_message(msg).map_err(|e| e.to_string())?;
            }
        }
        self.tracker
            .record(turn.usage, &turn.model, current_tier(now));
        if let Some((store, mut session)) = pending {
            session.model = turn.model;
            session.effort = turn.effort;
            session.turns += 1;
            session.tool_calls += turn.tool_calls as u64;
            (session.usage, session.cumulative_cost_usd) = self.tracker.cumulative_with_cost();
            session.plan = turn.plan;
            session.yolo = self.persisted_yolo.unwrap_or(turn.yolo);
            state.writer = Some(
                store
                    .create_committed_at(session, now)
                    .map_err(|e| e.to_string())?,
            );
        } else if let Some(w) = &mut state.writer {
            let (usage, cost) = self.tracker.cumulative_with_cost();
            w.update_metadata(|m| {
                *m.model = turn.model;
                *m.effort = turn.effort;
                *m.turns += 1;
                *m.tool_calls += turn.tool_calls as u64;
                *m.usage = usage;
                *m.cumulative_cost_usd = cost;
                *m.plan = turn.plan;
                *m.yolo = self.persisted_yolo.unwrap_or(turn.yolo);
            });
            w.save_atomic_at(now).map_err(|e| e.to_string())?;
        }
        state.turns += 1;
        // The event consumer may lag several turns behind the producer.
        let fifth = state.turns == 5;
        if let Some(snapshot) = &mut state.benchmark {
            snapshot.last = self.tracker.cumulative();
            if fifth {
                snapshot.fifth = Some(snapshot.last);
            }
        }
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
            explicit_plan: false,
            routes: Default::default(),
            max_subagents: 3,
            autopilot: false,
            persisted_yolo: None,
            defer_rpc_commits: false,
            benchmark: false,
            parent_command_guard: None,
            on_subagent_diagnostic: None,
            on_subagent_wake: None,
        })
    }

    /// Run tools in the disposable checkout provided at construction. Keep the
    /// session's original project metadata independent of that directory.
    pub fn isolate_benchmark(&mut self, guard: bash::CommandGuard) -> Result<(), String> {
        self.policy = Arc::new(
            self.policy
                .spawn_confined(&self.cwd, Default::default())
                .map_err(|e| e.to_string())?,
        );
        self.benchmark = true;
        self.parent_command_guard = Some(guard);
        self.bash.env_passthrough.clear();
        // Empty values for GIT_DIR and GIT_INDEX_FILE break Git discovery.
        // Bind every repository override explicitly to this private clone.
        let git = self.cwd.join(".git");
        self.bash.env_overrides = vec![
            ("GIT_DIR".into(), git.display().to_string()),
            ("GIT_COMMON_DIR".into(), git.display().to_string()),
            ("GIT_WORK_TREE".into(), self.cwd.display().to_string()),
            (
                "GIT_INDEX_FILE".into(),
                git.join("index").display().to_string(),
            ),
            (
                "GIT_OBJECT_DIRECTORY".into(),
                git.join("objects").display().to_string(),
            ),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES".into(), String::new()),
            ("GIT_CONFIG_COUNT".into(), "0".into()),
            ("GIT_CONFIG_PARAMETERS".into(), String::new()),
            ("GIT_ALLOW_PROTOCOL".into(), String::new()),
            ("BASH_ENV".into(), String::new()),
            (
                "CARGO_TARGET_DIR".into(),
                self.paths
                    .root()
                    .join("target")
                    .to_string_lossy()
                    .into_owned(),
            ),
            ("CARGO_NET_OFFLINE".into(), "true".into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            (
                "GIT_CONFIG_GLOBAL".into(),
                if cfg!(windows) { "NUL" } else { "/dev/null" }.into(),
            ),
            ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        ];
        // Git tracing can append to an arbitrary host file even for "git status".
        for (key, _) in std::env::vars_os() {
            let Some(key) = key.to_str() else { continue };
            let name = key.to_ascii_uppercase();
            if name.starts_with("GIT_TRACE") || name.starts_with("GIT_REDIRECT_STD") {
                self.bash.env_overrides.push((key.into(), String::new()));
            }
        }
        self.memory.auto_distill = false;
        self.options.auto_distill = false;
        Ok(())
    }

    pub async fn start(
        self,
        storage: Storage,
        cancel: &CancelSignal,
    ) -> Result<SessionRuntime, String> {
        self.start_detailed(storage, cancel)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn start_detailed(
        mut self,
        storage: Storage,
        cancel: &CancelSignal,
    ) -> Result<SessionRuntime, SessionStartError> {
        let (mut writer, history, create) = match storage {
            Storage::Save(writer) => (Some(writer), None, None),
            Storage::Memory(history) => (None, history, None),
            Storage::Create { store, session } => {
                if !session.messages.is_empty() || session.committed_message_count != 0 {
                    return Err(SessionStartError::Other(
                        "new session storage must start with no messages".into(),
                    ));
                }
                (None, None, Some((store, session)))
            }
        };
        let save = writer.is_some() || create.is_some();
        let prior = writer
            .as_ref()
            .map(SessionWriter::session)
            .or(history.as_ref());
        let initial_goal = prior
            .or_else(|| create.as_ref().map(|(_, s)| s))
            .map(|s| s.goal.clone())
            .unwrap_or_default();
        let id = match (&writer, &create) {
            (Some(writer), _) => writer.id().to_owned(),
            (_, Some((_, session))) => session.id.clone(),
            _ => generate_id().map_err(|err| SessionStartError::Other(err.to_string()))?,
        };
        let tracker = Arc::new(Tracker::new());
        let initial_counts = prior.map_or((0, 0), |s| (s.turns as usize, s.tool_calls as usize));
        let history = if let Some(s) = prior {
            if s.committed_message_count != s.messages.len() {
                return Err(SessionStartError::Other(
                    "resume requires a committed session prefix".into(),
                ));
            }
            tracker.set_base_locked(s.usage, s.cumulative_cost_usd);
            s.messages.clone()
        } else {
            vec![]
        };
        let store_ref = match (&writer, &create) {
            (Some(w), _) => w.path().parent().and_then(|dir| Store::at(dir).ok()),
            (_, Some((store, _))) => Some(store.clone()),
            _ => None,
        };
        let clock = self.memory.clock.clone();
        let cfg = &mut self.config;
        let bridge = PlanBridge::new(self.policy.clone());
        bridge.restore(plan::reconstruct_workflow(&history));
        if self.explicit_plan {
            self.policy.set_workflow(Workflow::PlanAnalyze);
        }
        let active_id = Arc::new(RwLock::new(id.clone()));
        let id_reader: Arc<dyn Fn() -> String + Send + Sync> = {
            let slot = active_id.clone();
            Arc::new(move || slot.read().unwrap().clone())
        };
        let live_model = Arc::new(RwLock::new(cfg.model.clone()));
        cfg.session_id = Some(id_reader.clone());
        self.options.save = save;
        if !save {
            cfg.checkpoint = None;
        }
        let initial_checkpoint = cfg.checkpoint.clone();
        let checkpoint_slot: CheckpointSlot = Arc::new(RwLock::new(initial_checkpoint.clone()));
        let skills_slot: SkillSetSlot = Arc::new(RwLock::new(self.skills.clone()));
        self.bash.checkpoint = initial_checkpoint;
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

        let (shell_config, mut diagnostics, mcp) = if self.benchmark {
            // Never discover executable project or user extensions for a benchmark.
            let allowed = if client.is_some() {
                "read,write,edit,grep,list_dir,bash,monitor,fim_complete"
            } else {
                "read,write,edit,grep,list_dir,bash,monitor"
            };
            if self.options.whitelist.is_empty() {
                self.options.whitelist = allowed;
            } else {
                let mut requested = self
                    .options
                    .whitelist
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .peekable();
                if requested.peek().is_none()
                    || requested.any(|name| !allowed.split(',').any(|s| s == name))
                {
                    return Err(SessionStartError::UnknownTools(format!(
                        "-tools: unknown tool(s): {}\navailable tools: {allowed}",
                        self.options.whitelist
                    )));
                }
            }
            (Default::default(), vec![], None)
        } else {
            let gate = ProjectGate::new(self.paths, &self.cwd, save);
            let checker = hooks::BashSyntaxChecker::with_executor(self.executor.clone());
            if cancel.is_cancelled() {
                return Err(SessionStartError::Cancelled);
            }
            let loaded = gate
                .load_hooks(self.approve.as_deref_mut(), &checker, Some(cancel))
                .await;
            if cancel.is_cancelled() {
                return Err(SessionStartError::Cancelled);
            }
            let project = gate.load_mcp(self.approve);
            let mut diagnostics = loaded.diagnostics;
            diagnostics.extend(project.diagnostics);
            let mcp = mcpconfig::assemble(mcpconfig::load_user(self.paths), project.config);
            (loaded.config, diagnostics, Some(mcp))
        };
        self.memory.save = save;
        self.memory.auto_distill &= self.options.auto_distill && client.is_some();
        if self.memory.distiller.is_none() {
            self.memory.distiller = client.clone().map(|c| Arc::new(Distiller::new(c)));
        }
        let manual_memory_distiller = self.memory.distiller.clone();
        let memory_project = self.memory.project.clone();
        // Capture caller-provided base hooks BEFORE registering parent MemoryHook,
        // bgNotifier, ShellRunner, or skill-distill so children never inherit duplicate
        // parent MemoryHook / ShellRunner or the parent's bgNotifier.
        let child_hooks = cfg.hooks.clone_for_subagent();
        let child_memory = self.memory.clone();
        let child_shell = shell_config.clone();
        let child_executor = self.executor.clone();
        let memory = Arc::new(MemoryHook::new(self.memory));
        memory.register(&mut cfg.hooks);
        let live = Arc::new(RwLock::new(crate::subagent::LiveLane::from(&*cfg)));
        let auto_dream = (save && !self.benchmark && memory_project.is_some()).then(|| {
            let hook = Arc::new(crate::dream_auto::AutoDream::new(
                self.paths,
                live.clone(),
                clock.clone(),
            ));
            cfg.hooks.register_session_start("auto-dream", hook.clone());
            hook
        });
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let worktrees = if self.benchmark {
            None
        } else {
            match arbitrate_tools::worktree::Manager::new(self.paths, &self.cwd) {
                Ok(manager) => Some(Arc::new(manager)),
                Err(error) => {
                    diagnostics.push(format!("worktree: {error}"));
                    None
                }
            }
        };
        let root = Paths::from_root(self.paths.root());
        let dir = self.cwd.clone();
        let (definitions, stats) = tokio::task::spawn_blocking(move || {
            let cfg = arbitrate_core::config::load_from(
                &root.root().join(arbitrate_core::config::FILENAME),
            )
            .ok();
            arbitrate_core::agenttypes::load_for_project(&dir, Some(&root), cfg.as_ref())
        })
        .await
        .map_err(|e| SessionStartError::Other(e.to_string()))?;
        diagnostics.extend(stats.errors);
        let templates = arbitrate_tools::spawner::Templates::new(Arc::new(definitions));
        let subagents = (save && !self.benchmark).then(|| {
            let on_diagnostic: Arc<dyn Fn(String) + Send + Sync> =
                self.on_subagent_diagnostic.unwrap_or_else(|| {
                    let sink = warnings.clone();
                    Arc::new(move |msg| sink.lock().unwrap().push(msg))
                });
            let on_wake: Arc<dyn Fn() + Send + Sync> =
                self.on_subagent_wake.unwrap_or_else(|| Arc::new(|| {}));
            let context = crate::subagent::Context {
                templates: templates.clone(),
                store: arbitrate_state::subagents::SubagentStore::new(self.paths, &self.cwd),
                clock: clock.clone(),
                tracker: tracker.clone(),
                policy: self.policy.clone(),
                active_id: active_id.clone(),
                worktrees: worktrees.clone(),
                on_diagnostic,
                on_wake,
            };
            let runner = crate::subagent::Production {
                autopilot: self.autopilot,
                live: live.clone(),
                routes: self.routes,
                max_turns: cfg.max_turns,
                max_tokens: cfg.max_tokens,
                date: self.date.clone(),
                project: self.project_section.clone(),
                project_id: project_id(&self.cwd),
                paths: Paths::from_root(self.paths.root()),
                skills: skills_slot.clone(),
                skill_stats: self.skill_stats.clone(),
                skill_install: self.skill_install.clone(),
                memory: child_memory,
                hooks: child_hooks,
                shell: child_shell,
                executor: child_executor,
                bash: tools::bash::BashOptions {
                    checkpoint: None,
                    ..self.bash.clone()
                },
                options: SessionOptions {
                    whitelist: "",
                    ..self.options.clone()
                },
                search: client.clone(),
                fim_model: self.fim_model.clone(),
                worktrees: worktrees.clone(),
            };
            Arc::new(crate::subagent::Manager::new(
                context,
                runner,
                self.max_subagents,
            ))
        });
        if let Some(sub) = &subagents {
            cfg.hooks.register_pre_prompt(
                "subagent-notifier",
                Arc::new(crate::subagent::Notifier::new(sub.clone())),
            );
        }
        let log = warnings.clone();
        let shell = hooks::ShellRunner::new(
            shell_config,
            hooks::ShellContext {
                version: env!("CARGO_PKG_VERSION").into(),
                session_id: id.clone(),
                project_id: project_id(&self.cwd),
                cwd: self.cwd.clone(),
            },
            AuditLog::for_session(self.paths, save),
            move |s| log.lock().unwrap().push(s.to_owned()),
        )
        .with_session_id_source(id_reader.clone())
        .with_executor(self.executor);
        Arc::new(shell).register(&mut cfg.hooks);
        // Register even when currently disabled: a later /new re-reads the switch.
        // A memory-only session has neither a cadence file nor a draft writer.
        let (skill_distill, manual_skill_distill) =
            match (save && !self.benchmark, &client, &store_ref) {
                (true, Some(client), Some(store)) => {
                    let distiller = skilldistill::Distiller::new(client.clone()).with_model(
                        std::env::var(skilldistill::ENV_SKILL_DISTILL_MODEL).unwrap_or_default(),
                    );
                    let manual = ManualSkillDistill {
                        distiller: Arc::new(distiller),
                        drafts: Arc::new(DraftStore::new(
                            self.paths.user_skills(),
                            Some(clock.clone()),
                        )),
                    };
                    let hook = Arc::new(AutoHook::new(AutoOptions {
                        project_id: project_id(&self.cwd),
                        project_dir: self.paths.project_dir(&self.cwd),
                        distiller: manual.distiller.clone(),
                        sessions: Arc::new(store.clone()),
                        drafts: manual.drafts.clone(),
                        stats: self.skill_stats.as_ref().map(|(writer, _)| writer.clone()),
                        skills: skills_slot.clone(),
                        memory: memory_project.clone(),
                        clock: clock.clone(),
                        enabled: Arc::new(|| {
                            skilldistill::auto_enabled_from(
                                std::env::var(skilldistill::ENV_AUTO_SKILL_DISTILL)
                                    .ok()
                                    .as_deref(),
                            )
                        }),
                        warnings: warnings.clone(),
                    }));
                    cfg.hooks
                        .register_session_start("skill-distill", hook.clone());
                    (Some(hook), Some(manual))
                }
                _ => (None, None),
            };
        let settings = cfg.think_settings.clone();
        if let Some(guard) = self.parent_command_guard {
            self.bash.command_guard = Some(guard);
        }
        let path_dirs = self.bash.path_dirs.clone();
        let wrapped_skill_stats = self.skill_stats.clone().map(|(writer, inner_env)| {
            let sid = active_id.clone();
            let model_slot = live_model.clone();
            let env_fn: skill::EnvFn = Arc::new(move || {
                let mut env = inner_env();
                env.session_id = sid.read().unwrap().clone();
                let current_model = model_slot.read().unwrap().clone();
                if !current_model.is_empty() {
                    env.model = current_model;
                }
                env
            });
            (writer, env_fn)
        });
        let deps = tools::BuiltinDependencies {
            worktrees: worktrees.clone(),
            ask_user: self.ask_user,
            proposal_sink: bridge.clone(),
            proposal: propose::Options {
                duplicate_checker: Some(bridge.clone()),
                progress_reporter: Some(bridge.clone()),
                artifact_writer: save.then(|| {
                    plan::artifact::Writer::with_session_id_source(
                        self.paths,
                        &self.cwd,
                        id_reader.clone(),
                        true,
                        clock.clone(),
                    )
                }),
                ..Default::default()
            },
            plan: bridge.plan.clone(),
            jobs: Arc::new(bgjob::Manager::new()),
            lsp: Arc::new(lspclient::Manager::new(&self.cwd)),
            bash: self.bash,
            skills: self.skills.clone(),
            skill_stats: wrapped_skill_stats,
            skill_install: self.skill_install,
            memory: tools::MemoryDependencies {
                project: memory_project.clone(),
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
        let mcp = mcp.as_ref().map(|config| tools::McpOptions {
            config,
            cwd: &self.cwd,
            path_dirs: &path_dirs,
            process_limits: Default::default(),
            discovery: Default::default(),
        });
        let mut wakeup_diagnostic = None;
        let wakeup = if save && !self.benchmark {
            let path = self.paths.cron_jobs();
            let store = tokio::task::spawn_blocking(move || {
                let store = RoutineStore::new(path);
                store.check_creation_access().map(|()| store)
            });
            match store.await {
                Ok(Ok(store)) => Some(Arc::new(store)),
                Ok(Err(error)) => {
                    wakeup_diagnostic = Some(format!(
                        "wakeup: cron store unavailable, schedule_wakeup tool not registered: {error}"
                    ));
                    None
                }
                Err(error) => {
                    wakeup_diagnostic = Some(format!("wakeup: cron store check failed: {error}"));
                    None
                }
            }
        } else {
            None
        };
        let dynamic_slots = DynamicSessionSlots {
            agent: subagents.as_ref().map(|m| {
                (
                    templates.clone(),
                    m.clone() as Arc<dyn arbitrate_tools::spawner::AgentSpawner>,
                )
            }),
            checkpoint: save.then(|| checkpoint_slot.clone()),
            skills: Some(skills_slot.clone()),
            wakeup,
        };
        let tools = Arc::new(
            tools::assemble_session_with_slots(
                Registry::new(),
                deps,
                dynamic_slots,
                self.options,
                mcp,
                cancel,
            )
            .await
            .map_err(|error| match (error, wakeup_diagnostic.as_ref()) {
                (error @ SessionToolError::UnknownTools { .. }, Some(warning)) => {
                    SessionStartError::UnknownTools(format!("{error}\n{warning}"))
                }
                (error, _) => error.into(),
            })?,
        );
        diagnostics.extend(wakeup_diagnostic);
        if cancel.is_cancelled() {
            tools.shutdown().await;
            return Err(SessionStartError::Cancelled);
        }
        diagnostics.extend(tools.startup_diagnostics().iter().map(ToString::to_string));
        memory.set_recall_registered(tools.registry().contains("memory_recall"));
        let date = self.date;
        let project_section = self.project_section;
        let header = sysprompt::Header {
            cwd: self.cwd.display().to_string(),
            date: date.clone(),
            project_section: project_section.clone(),
            skill_manifest: self.skills.manifest(),
            mcp_section: tools.mcp_section().into(),
        };
        cfg.system_prompt = sysprompt::compose(
            &header,
            sysprompt::mode_label(self.policy.pref(), self.policy.workflow()),
        );
        let names = tools.registry().names();
        if let Some(manager) = &subagents {
            manager.bind(&tools);
        }
        diagnostics.extend(templates.warnings(&names));
        if let Some(prior) = prior.filter(|session| !session.tools.is_empty())
            && prior.tools.iter().collect::<BTreeSet<_>>() != names.iter().collect()
        {
            diagnostics.push("tools: 工具集变了，缓存会失效一次".into());
        }
        let create = create.map(|(store, mut session)| {
            session.system_prompt.clone_from(&cfg.system_prompt);
            if !self.benchmark {
                session.cwd.clone_from(&header.cwd);
            }
            session.tools.clone_from(&names);
            session.plan = self.policy.workflow() != Workflow::None;
            (store, session)
        });
        if let Some(w) = &mut writer {
            w.update_metadata(|m| {
                *m.system_prompt = cfg.system_prompt.clone();
                if !self.benchmark {
                    *m.cwd = header.cwd.clone();
                }
                *m.tools = names;
            });
        }
        let ledger = Arc::new(Ledger {
            defer_rpc_commits: self.defer_rpc_commits,
            goal: RwLock::new(initial_goal),
            goal_active: AtomicBool::new(false),
            persisted_yolo: self.persisted_yolo,
            state: Mutex::new(CommitState {
                benchmark: self.benchmark.then(|| BenchmarkUsage {
                    last: tracker.cumulative(),
                    fifth: None,
                }),
                pending: None,
                session_id: Some(id.clone()),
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
        let mut agent = Agent::new(self.config, history);
        agent.set_checkpoint_slot(checkpoint_slot.clone());
        agent.set_live_model_slot(live_model);
        if save {
            agent.child_lane = Some(live);
            agent.update_child_lane();
        }
        let started = hooks::SessionStartEvent {
            id: id.clone(),
            model: agent.model().into(),
            cwd: self.cwd.clone(),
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
            initial_counts,
            agent,
            tracker,
            id,
            diagnostics,
            tools,
            worktrees,
            subagents,
            agent_templates: templates,
            bridge,
            router,
            memory,
            auto_dream,
            skill_distill,
            manual_memory_distiller,
            manual_skill_distill,
            memory_project,
            policy: self.policy,
            user_skills_dir: self.paths.user_skills(),
            cwd: self.cwd,
            date,
            project_section,
            store: store_ref,
            active_id,
            checkpoint_slot,
            skills_slot,
            warnings,
            ledger,
        };
        if cancel.is_cancelled() {
            // Startup never completed; do not delete pre-existing checkpoints or create lock files.
            *session.checkpoint_slot.write().unwrap() = None;
            session.shutdown().await;
            return Err(SessionStartError::Cancelled);
        }
        // Session-start hooks can observe cancellation. Publish only once startup succeeds.
        if self.defer_rpc_commits {
            session.ledger.state.lock().unwrap().pending = create;
        } else if let Some((store, new_session)) = create {
            match store.create(new_session) {
                Ok(writer) => session.ledger.state.lock().unwrap().writer = Some(writer),
                Err(error) => {
                    // Never owned this session ID; do not touch another session's checkpoints.
                    *session.checkpoint_slot.write().unwrap() = None;
                    session.shutdown().await;
                    return Err(SessionStartError::Other(error.to_string()));
                }
            }
        }
        Ok(session)
    }
}
impl SessionRuntime {
    pub fn policy(&self) -> &Arc<Policy> {
        &self.policy
    }

    /// Switches the active provider lane and model while idle, refreshing the
    /// document router and send-time file resolver so DeepSeek uploads, cost
    /// tracking (`TrackerCostSink`), `--no-save` isolation, and the injected
    /// clock remain aligned with the new lane.
    pub fn set_lane_with_assets(
        &mut self,
        lane: Lane,
        model: &str,
        paths: &Paths,
    ) -> Result<(), String> {
        self.agent.set_lane(lane, model)?;
        let uploader = match &self.agent.cfg.lane {
            Lane::DeepSeek(client) => Some(client.clone() as Arc<dyn FileUploader>),
            Lane::Provider(_) => None,
        };
        let cost = Arc::new(TrackerCostSink(self.tracker.clone()));
        self.router = Router::new(
            self.cwd.clone(),
            self.is_saving().then_some(paths),
            uploader.clone(),
            Some(cost),
        );
        let dir = paths.project_assets(&self.cwd);
        self.agent.cfg.file_resolver = Some(Arc::new(OwnedFileResolver::new(
            Some(Arc::new(move |name| {
                assets::load_doc_bytes(&dir, name).map_err(|e| e.to_string())
            })),
            uploader,
            Some(self.ledger.clock.clone()),
        )));
        Ok(())
    }

    pub fn store(&self) -> Option<&Store> {
        self.store.as_ref()
    }

    /// Includes the resumed prefix without charging those turns to end hooks again.
    pub fn counts(&self) -> (usize, usize) {
        let state = self.ledger.state.lock().unwrap();
        (
            self.initial_counts.0.saturating_add(state.turns),
            self.initial_counts.1.saturating_add(state.calls),
        )
    }

    pub fn created_at(&self) -> Option<i64> {
        let state = self.ledger.state.lock().unwrap();
        state
            .writer
            .as_ref()
            .map(|w| w.session().created_at)
            .or_else(|| {
                state
                    .pending
                    .as_ref()
                    .map(|(_, session)| session.created_at)
            })
    }

    pub async fn sync_settings(&self) -> Result<(), String> {
        if self.ledger.is_failed() || !self.is_saving() {
            return Ok(());
        }
        self.sync_parent_before_switch().await
    }

    pub fn memory_project(&self) -> Option<&Arc<ProjectMemory>> {
        self.memory_project.as_ref()
    }

    pub fn manual_distill(&self) -> Result<ManualDistill, String> {
        if self.agent.is_active() {
            return Err("wait for the current turn to finish".into());
        }
        if self.ledger.is_failed() {
            return Err("session must be reopened after a failed commit".into());
        }
        let memory = self
            .memory_project
            .as_ref()
            .filter(|_| self.is_saving())
            .ok_or("writable project memory is unavailable in this session")?;
        let memory_distiller = self
            .manual_memory_distiller
            .as_ref()
            .ok_or("DeepSeek memory distillation is unavailable in this session")?;
        Ok(ManualDistill {
            memory: memory.clone(),
            memory_distiller: memory_distiller.clone(),
            skill: self.manual_skill_distill.clone(),
            clock: self.ledger.clock.clone(),
        })
    }

    pub fn checkpoint(&self) -> Option<Arc<CheckpointManager>> {
        self.checkpoint_slot.read().unwrap().clone()
    }

    /// Cumulative totals and this run's fifth successful commit, if observed.
    pub fn benchmark_usage(&self) -> (Usage, Option<Usage>) {
        let state = self.ledger.state.lock().unwrap();
        let Some(snapshot) = &state.benchmark else {
            return (self.tracker.cumulative(), None);
        };
        let total = if state.failed {
            snapshot.last
        } else {
            self.tracker.cumulative()
        };
        (total, snapshot.fifth)
    }

    pub fn is_saving(&self) -> bool {
        self.ledger.has_writer()
    }

    pub fn skills(&self) -> Arc<SkillSet> {
        self.skills_slot.read().unwrap().clone()
    }

    pub fn turn_version(&self) -> u64 {
        self.agent.turn_version()
    }

    /// Captures a lock-free snapshot and detached [`Predictor`] for background next-turn suggestions.
    pub fn history_snapshot(&self) -> Result<Option<PredictionSnapshot>, String> {
        if self.ledger.goal_active() || self.ledger.is_failed() {
            return Ok(None);
        }
        let Some(prep) = self.agent.prepare_prediction()? else {
            return Ok(None);
        };
        Ok(Some(PredictionSnapshot {
            token: PredictionToken {
                session_id: self.id.clone(),
                turn_version: prep.turn_version,
            },
            history: prep.history,
            predictor: Predictor::new(prep.client.as_ref().clone()),
        }))
    }

    /// Commits a background prediction if and only if the runtime is idle, the token still matches
    /// the current session and turn version, the final message is a non-tool assistant message,
    /// and cancellation has not fired.
    pub async fn record_prediction(
        &mut self,
        token: &PredictionToken,
        prediction: &str,
        cancel: &CancelSignal,
    ) -> Result<bool, String> {
        if self.ledger.goal_active() || cancel.is_cancelled() || prediction.trim().is_empty() {
            return Ok(false);
        }
        if self.agent.is_active() {
            return Err("agent: prompt in progress".into());
        }
        if self.agent.is_commit_failed() || self.ledger.is_failed() {
            return Err("session must be reopened after a failed commit".into());
        }
        if token.session_id != self.id || token.turn_version != self.agent.turn_version() {
            return Ok(false);
        }
        let messages = self.agent.messages();
        if !messages
            .last()
            .is_some_and(|m| m.role == "assistant" && m.tool_calls.is_empty())
        {
            return Ok(false);
        }

        if self.is_saving() {
            let ledger = self.ledger.clone();
            let text = prediction.to_owned();
            let cancel = cancel.clone();
            let saved = tokio::task::spawn_blocking(move || {
                // Cancellation can arrive while this write waits for a blocking worker.
                if cancel.is_cancelled() {
                    return Ok(false);
                }
                ledger.prediction(&text).map(|()| true)
            })
            .await
            .map_err(|e| format!("prediction save task failed: {e}"))??;
            if !saved {
                return Ok(false);
            }
        } else if cancel.is_cancelled() {
            return Ok(false);
        }
        self.agent.attach_predicted_next(prediction)?;
        Ok(true)
    }

    /// Captures the current session/version token before running a detached or direct compaction.
    pub fn compact_token(&self) -> Result<PredictionToken, String> {
        self.ensure_switch_ready()?;
        Ok(PredictionToken {
            session_id: self.id.clone(),
            turn_version: self.agent.turn_version(),
        })
    }

    /// Summarises the conversation and switches to a summary child session (preserving the parent
    /// session intact when persistent, or updating in-memory history under `--no-save`).
    pub async fn compact_session(
        &mut self,
        cancel: &CancelSignal,
        make_checkpoint: impl FnOnce(&str) -> Option<Arc<CheckpointManager>>,
    ) -> Result<CompactOutcome, String> {
        let token = self.compact_token()?;
        if self.is_saving() {
            self.sync_parent_before_switch().await?;
        }
        let (summary, usage) = self
            .agent
            .summarise(cancel)
            .await
            .map_err(|err| err.message)?;
        self.apply_compact_summary(&token, summary, usage, cancel, make_checkpoint)
            .await
    }

    /// Applies an already computed summary if its `(session_id, turn_version)` token is still current.
    pub async fn apply_compact_summary(
        &mut self,
        token: &PredictionToken,
        summary: String,
        usage: Usage,
        cancel: &CancelSignal,
        make_checkpoint: impl FnOnce(&str) -> Option<Arc<CheckpointManager>>,
    ) -> Result<CompactOutcome, String> {
        if cancel.is_cancelled() {
            return Err("compact cancelled".into());
        }
        self.ensure_switch_ready()?;
        if token.session_id != self.id || token.turn_version != self.agent.turn_version() {
            return Err("compact summary is stale".into());
        }
        // Wait for any managed tool tasks (e.g., abandoned subagents) before reading
        // tracker totals or mutating session/checkpoint state.
        self.tools.wait_tasks_idle().await;
        if cancel.is_cancelled() {
            return Err("compact cancelled".into());
        }

        let bootstrap = vec![
            Message {
                role: "user".into(),
                content: format!(
                    "Here is a summary of our earlier conversation. Continue from this context:\n\n{summary}"
                ),
                ..Message::default()
            },
            Message {
                role: "assistant".into(),
                content: "Understood — I have the context. Ready to continue.".into(),
                ..Message::default()
            },
        ];

        let now = (self.ledger.clock)();
        let tier = current_tier(now);
        let model = self.agent.model().to_owned();
        let summary_cost = pricing::cost(&model, tier, &usage);

        if !self.is_saving() {
            let next_cp = make_checkpoint(&self.id);
            if next_cp.is_some() {
                return Err("checkpoints cannot be attached when --no-save is active".into());
            }
            if cancel.is_cancelled() {
                return Err("compact cancelled".into());
            }
            self.tracker.record(usage, &model, tier);
            self.tracker.seal();
            self.agent.reset(bootstrap)?;
            return Ok(CompactOutcome {
                snapshot_id: None,
                active_id: self.id.clone(),
                diagnostics: Vec::new(),
            });
        }

        let store = self
            .store
            .clone()
            .ok_or_else(|| "persistent session missing backing store".to_owned())?;
        self.sync_parent_before_switch().await?;

        let parent_id = self.id.clone();
        let child_id = generate_id_at(now).map_err(|e| e.to_string())?;
        let next_cp = make_checkpoint(&child_id);
        self.validate_checkpoint_target(&child_id, next_cp.as_ref())?;

        let (mut total_usage, base_cost) = self.tracker.cumulative_with_cost();
        total_usage += usage;
        let total_cost = base_cost + summary_cost;
        let child = Session {
            schema_version: SCHEMA_VERSION,
            id: child_id.clone(),
            created_at: now,
            updated_at: now,
            model: model.clone(),
            yolo: self.policy.pref() == Preference::Yolo,
            plan: self.policy.workflow() != Workflow::None,
            goal: self.goal(),
            cwd: self.cwd.display().to_string(),
            system_prompt: self.agent.cfg.system_prompt.clone(),
            turns: 0,
            tool_calls: 0,
            usage: total_usage,
            cumulative_cost_usd: total_cost,
            committed_message_count: 0,
            parent_id: parent_id.clone(),
            effort: self.agent.effort().to_owned(),
            tools: self.tools.registry().names(),
            messages: bootstrap.clone(),
        };

        let cancel = cancel.clone();
        let child_writer = tokio::task::spawn_blocking(move || {
            if cancel.is_cancelled() {
                return Err("compact cancelled".into());
            }
            store
                .create_committed_at(child, now)
                .map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| format!("compact child publish task failed: {e}"))??;

        // Point of no return: child session is atomically published and locked.
        self.tracker.record(usage, &model, tier);
        self.tracker.seal();
        self.agent.reset(bootstrap)?;
        let old_writer = self.swap_active_session(child_id.clone(), Some(child_writer));
        let old_cp = self.swap_checkpoint(next_cp);
        let diagnostics = Self::cleanup_old_checkpoint(old_cp).await;
        if let Some(writer) = old_writer {
            if let Some(sub) = &self.subagents {
                sub.retain_parent_lock(parent_id.clone(), writer.into_lock());
            } else {
                drop(writer);
            }
        }

        Ok(CompactOutcome {
            snapshot_id: Some(parent_id),
            active_id: child_id,
            diagnostics,
        })
    }

    /// Forks the current persistent session with its full committed history into a new child session.
    /// Explicitly rejected under `--no-save`.
    pub async fn fork_session(
        &mut self,
        make_checkpoint: impl FnOnce(&str) -> Option<Arc<CheckpointManager>>,
    ) -> Result<ForkOutcome, String> {
        let (_source, cancel) = arbitrate_tools::cancel::CancelSource::new();
        self.fork_session_cancellable(&cancel, make_checkpoint)
            .await
    }

    /// Accept cancellation up to the admission of the child publication, just
    /// like compaction. After publication the caller must consume the new ID.
    pub async fn fork_session_cancellable(
        &mut self,
        cancel: &CancelSignal,
        make_checkpoint: impl FnOnce(&str) -> Option<Arc<CheckpointManager>>,
    ) -> Result<ForkOutcome, String> {
        if cancel.is_cancelled() {
            return Err("branch cancelled".into());
        }
        self.ensure_switch_ready()?;
        if !self.is_saving() {
            return Err("/branch is unavailable when --no-save is active".into());
        }
        // Wait for any managed tool tasks (e.g., abandoned subagents) before reading
        // tracker totals or swapping active session/checkpoint state.
        self.tools.wait_tasks_idle().await;
        if cancel.is_cancelled() {
            return Err("branch cancelled".into());
        }
        let store = self
            .store
            .clone()
            .ok_or_else(|| "persistent session missing backing store".to_owned())?;
        self.sync_parent_before_switch().await?;

        let now = (self.ledger.clock)();
        let parent_snapshot = {
            let state = self.ledger.state.lock().unwrap();
            let writer = state
                .writer
                .as_ref()
                .ok_or_else(|| "/branch is unavailable when --no-save is active".to_owned())?;
            if writer.id() != self.id {
                return Err("active writer id mismatch".into());
            }
            if writer.session().committed_message_count != writer.session().messages.len() {
                return Err("parent session has uncommitted messages".into());
            }
            writer.session().clone()
        };

        let parent_id = parent_snapshot.id.clone();
        let mut child = parent_snapshot.fork_at(now).map_err(|e| e.to_string())?;
        // Session::fork_at clears effort, tools, usage, and cumulative_cost_usd; backfill
        // from active runtime state while keeping turns = 0 and tool_calls = 0.
        child.model = self.agent.model().to_owned();
        child.effort = self.agent.effort().to_owned();
        child.tools = self.tools.registry().names();
        child.cwd = self.cwd.display().to_string();
        child.system_prompt = self.agent.cfg.system_prompt.clone();
        child.plan = self.policy.workflow() != Workflow::None;
        child.yolo = self.policy.pref() == Preference::Yolo;
        let (usage, cost) = self.tracker.cumulative_with_cost();
        child.usage = usage;
        child.cumulative_cost_usd = cost;
        child.turns = 0;
        child.tool_calls = 0;

        let child_id = child.id.clone();
        let next_cp = make_checkpoint(&child_id);
        self.validate_checkpoint_target(&child_id, next_cp.as_ref())?;

        let cancel = cancel.clone();
        let child_writer = tokio::task::spawn_blocking(move || {
            if cancel.is_cancelled() {
                return Err("branch cancelled".into());
            }
            store
                .create_committed_at(child, now)
                .map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| format!("fork child publish task failed: {e}"))??;

        // Point of no return: retain full conversation history & shared tracker totals,
        // bump turn version so parent-session predictions cannot commit onto child.
        self.agent.bump_turn_version();
        let old_writer = self.swap_active_session(child_id.clone(), Some(child_writer));
        let old_cp = self.swap_checkpoint(next_cp);
        let diagnostics = Self::cleanup_old_checkpoint(old_cp).await;
        if let Some(writer) = old_writer {
            if let Some(sub) = &self.subagents {
                sub.retain_parent_lock(parent_id.clone(), writer.into_lock());
            } else {
                drop(writer);
            }
        }

        Ok(ForkOutcome {
            parent_id,
            active_id: child_id,
            diagnostics,
        })
    }

    /// Starts a brand-new root session (`/clear` / `/new`), hot-reloading skills without
    /// re-reading `AGENTS.md`, resetting shared tracker totals in place, and preserving the
    /// old session untouched if creation fails.
    pub async fn reset_for_new(
        &mut self,
        cancel: &CancelSignal,
        target_workflow: Option<Workflow>,
        reload_skills: Option<SkillReloader>,
        make_checkpoint: impl FnOnce(&str) -> Option<Arc<CheckpointManager>>,
    ) -> Result<NewSessionOutcome, String> {
        if cancel.is_cancelled() {
            return Err("new session cancelled".into());
        }
        self.ensure_switch_ready()?;
        // Wait for any managed tool tasks (e.g., abandoned subagents) before syncing,
        // reloading skills, creating the new session, or firing SessionEnd hooks.
        self.tools.wait_tasks_idle().await;
        if cancel.is_cancelled() {
            return Err("new session cancelled".into());
        }

        if self.is_saving() {
            self.sync_parent_before_switch().await?;
        }

        let target_wf = target_workflow.unwrap_or_else(|| {
            if self.policy.workflow() == Workflow::PlanExecute {
                Workflow::PlanAnalyze
            } else {
                self.policy.workflow()
            }
        });
        let pref = self.policy.pref();
        let mode_label = sysprompt::mode_label(pref, target_wf);
        let plan_flag = target_wf != Workflow::None;
        let yolo_flag = pref == Preference::Yolo;

        let mut diagnostics = Vec::new();
        let current_skills = self.skills();
        let user_skills_dir = self.user_skills_dir.clone();
        let cwd = self.cwd.clone();
        let reload_result = tokio::task::spawn_blocking(move || match reload_skills {
            Some(loader) => loader(),
            None => {
                let (set, _stats) = state_skill::load(&state_skill::LoadOptions {
                    project_dir: Some(cwd),
                    user_skills_dir: Some(user_skills_dir),
                });
                Ok(Arc::new(set))
            }
        })
        .await
        .map_err(|e| format!("skill reload task failed: {e}"))?;

        let new_skills = match reload_result {
            Ok(set) => set,
            Err(error) => {
                diagnostics.push(format!("skills reload failed (kept previous): {error}"));
                current_skills
            }
        };
        if cancel.is_cancelled() {
            return Err("new session cancelled".into());
        }

        let header = sysprompt::Header {
            cwd: self.cwd.display().to_string(),
            date: self.date.clone(),
            project_section: self.project_section.clone(),
            skill_manifest: new_skills.manifest(),
            mcp_section: self.tools.mcp_section().into(),
        };
        let new_prompt = sysprompt::compose(&header, mode_label);

        let now = (self.ledger.clock)();
        let new_id = generate_id_at(now).map_err(|e| e.to_string())?;
        let next_cp = make_checkpoint(&new_id);
        self.validate_checkpoint_target(&new_id, next_cp.as_ref())?;

        // Create the new persistent session BEFORE firing old SessionEnd or touching old state.
        let new_writer = if self.is_saving() {
            let store = self
                .store
                .clone()
                .ok_or_else(|| "persistent session missing backing store".to_owned())?;
            let new_session = Session {
                schema_version: SCHEMA_VERSION,
                id: new_id.clone(),
                created_at: now,
                updated_at: now,
                model: self.agent.model().to_owned(),
                yolo: yolo_flag,
                plan: plan_flag,
                goal: String::new(),
                cwd: self.cwd.display().to_string(),
                system_prompt: new_prompt.clone(),
                turns: 0,
                tool_calls: 0,
                usage: Usage::default(),
                cumulative_cost_usd: 0.0,
                committed_message_count: 0,
                parent_id: String::new(),
                effort: self.agent.effort().to_owned(),
                tools: self.tools.registry().names(),
                messages: Vec::new(),
            };
            let cancel = cancel.clone();
            let writer = tokio::task::spawn_blocking(move || {
                if cancel.is_cancelled() {
                    return Err("new session cancelled".into());
                }
                store.create(new_session).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| format!("new session create task failed: {e}"))??;
            Some(writer)
        } else {
            if cancel.is_cancelled() {
                return Err("new session cancelled".into());
            }
            None
        };

        // The blocking create may have finished after a cancellation. Discard only
        // the freshly created, still exclusively locked header before touching P1.
        if cancel.is_cancelled() {
            if let Some(writer) = new_writer {
                tokio::task::spawn_blocking(move || {
                    std::fs::remove_file(writer.path()).map_err(|error| {
                        format!(
                            "new session cancelled; cleanup {}: {error}",
                            writer.path().display()
                        )
                    })
                })
                .await
                .map_err(|error| format!("new session cancellation cleanup: {error}"))??;
            }
            return Err("new session cancelled".into());
        }

        // Point of no return: cancel & drain old-session background subagents, flush
        // committed `notified` writes, bump generation, and discard undelivered old notices
        // before snapshotting SessionEnd stats, firing SessionEnd hooks, or resetting tracker.
        let admission_guard = match &self.subagents {
            Some(sub) => Some(sub.reset_for_new_session().await),
            None => None,
        };

        // Point of no return: fire old SessionEnd ONCE with old identity & stats.
        let previous_id = self.id.clone();
        let end_event = {
            let state = self.ledger.state.lock().unwrap();
            hooks::SessionEndEvent {
                id: previous_id.clone(),
                turns: state.turns,
                tool_calls: state.calls,
                usage: self.tracker.cumulative(),
            }
        };
        diagnostics.extend(
            self.agent
                .cfg
                .hooks
                .notify_session_end(&end_event, None)
                .await
                .into_iter()
                .map(|w| w.message),
        );

        // Apply atomic state handoff.
        self.policy.set_workflow(target_wf);
        self.bridge.reset();
        let old_writer = self.swap_active_session(new_id.clone(), new_writer);
        *self.skills_slot.write().unwrap() = new_skills;
        self.tracker.reset();
        self.agent.set_system_prompt(new_prompt)?;
        self.agent.reset(Vec::new())?;
        let old_cp = self.swap_checkpoint(next_cp);
        drop(admission_guard);

        diagnostics.extend(Self::cleanup_old_checkpoint(old_cp).await);
        drop(old_writer);

        // As with SessionEnd, cancellation must not interrupt hooks after publication.
        let start_event = hooks::SessionStartEvent {
            id: new_id.clone(),
            model: self.agent.model().into(),
            cwd: self.cwd.clone(),
            resumed: false,
        };
        diagnostics.extend(
            self.agent
                .cfg
                .hooks
                .notify_session_start(&start_event, None)
                .await
                .into_iter()
                .map(|w| w.message),
        );

        Ok(NewSessionOutcome {
            previous_id,
            active_id: new_id,
            diagnostics,
        })
    }

    fn ensure_switch_ready(&self) -> Result<(), String> {
        if self.agent.is_active() {
            return Err("agent: prompt in progress".into());
        }
        if self.agent.is_commit_failed() || self.ledger.is_failed() {
            return Err("session must be reopened after a failed commit".into());
        }
        Ok(())
    }

    fn validate_checkpoint_target(
        &self,
        target_id: &str,
        cp: Option<&Arc<CheckpointManager>>,
    ) -> Result<(), String> {
        let Some(cp) = cp else {
            return Ok(());
        };
        if !self.is_saving() {
            return Err("checkpoints are disabled when --no-save is active".into());
        }
        if cp.session_id() != target_id {
            return Err(format!(
                "checkpoint session_id {:?} does not match target {:?}",
                cp.session_id(),
                target_id
            ));
        }
        if cp.project_abs() != self.cwd {
            return Err(format!(
                "checkpoint project {:?} does not match session cwd {:?}",
                cp.project_abs(),
                self.cwd
            ));
        }
        Ok(())
    }

    async fn sync_parent_before_switch(&self) -> Result<(), String> {
        let ledger = self.ledger.clone();
        let active_id = self.id.clone();
        let model = self.agent.model().to_owned();
        let effort = self.agent.effort().to_owned();
        let plan_flag = self.policy.workflow() != Workflow::None;
        let yolo_flag = self
            .ledger
            .persisted_yolo
            .unwrap_or(self.policy.pref() == Preference::Yolo);
        let system_prompt = self.agent.cfg.system_prompt.clone();
        tokio::task::spawn_blocking(move || {
            let mut state = ledger.state.lock().unwrap();
            if state.failed {
                return Err("session must be reopened after a failed commit".into());
            }
            let Some(writer) = state.writer.as_mut() else {
                return Ok(());
            };
            if writer.id() != active_id {
                return Err("active session writer id mismatch".into());
            }
            if writer.session().committed_message_count != writer.session().messages.len() {
                return Err("parent session has uncommitted messages".into());
            }
            let s = writer.session();
            let dirty = s.model != model
                || s.effort != effort
                || s.plan != plan_flag
                || s.yolo != yolo_flag
                || s.system_prompt != system_prompt;
            if dirty {
                let prev_model = s.model.clone();
                let prev_effort = s.effort.clone();
                let prev_plan = s.plan;
                let prev_yolo = s.yolo;
                let prev_system_prompt = s.system_prompt.clone();
                writer.update_metadata(|m| {
                    *m.model = model;
                    *m.effort = effort;
                    *m.plan = plan_flag;
                    *m.yolo = yolo_flag;
                    *m.system_prompt = system_prompt;
                });
                let now = (ledger.clock)();
                if let Err(err) = writer.save_atomic_at(now) {
                    writer.update_metadata(|m| {
                        *m.model = prev_model;
                        *m.effort = prev_effort;
                        *m.plan = prev_plan;
                        *m.yolo = prev_yolo;
                        *m.system_prompt = prev_system_prompt;
                    });
                    return Err(err.to_string());
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("parent sync task failed: {e}"))?
    }

    fn swap_active_session(
        &mut self,
        new_id: String,
        new_writer: Option<SessionWriter>,
    ) -> Option<SessionWriter> {
        let mut state = self.ledger.state.lock().unwrap();
        let old_writer = state.writer.take();
        state.pending = None;
        state.session_id = Some(new_id.clone());
        *self.ledger.goal.write().unwrap() = new_writer
            .as_ref()
            .map(|writer| writer.session().goal.clone())
            .unwrap_or_default();
        state.writer = new_writer;
        state.turns = 0;
        state.calls = 0;
        self.initial_counts = (0, 0);
        drop(state);
        self.id = new_id.clone();
        *self.active_id.write().unwrap() = new_id;
        old_writer
    }

    fn swap_checkpoint(
        &self,
        next: Option<Arc<CheckpointManager>>,
    ) -> Option<Arc<CheckpointManager>> {
        std::mem::replace(&mut *self.checkpoint_slot.write().unwrap(), next)
    }

    async fn cleanup_old_checkpoint(old_cp: Option<Arc<CheckpointManager>>) -> Vec<String> {
        let mut warnings = Vec::new();
        if let Some(cp) = old_cp
            && let Err(error) = tokio::task::spawn_blocking(move || cp.on_session_end()).await
        {
            warnings.push(format!("checkpoint cleanup task failed: {error}"));
        }
        warnings
    }

    pub async fn shutdown(self) -> Vec<String> {
        self.agent.disconnect();
        if let Some(hook) = &self.auto_dream {
            hook.shutdown().await;
        }
        if let Some(hook) = &self.skill_distill {
            hook.shutdown().await;
        }
        self.agent.wait_idle().await;
        if let Some(sub) = &self.subagents {
            sub.shutdown().await;
        }
        let mut warnings = self.tools.shutdown().await;
        let (event, owns_session) = {
            let state = self.ledger.state.lock().unwrap();
            if state.failed {
                warnings.push("session commit failed".into());
            }
            let event = hooks::SessionEndEvent {
                id: self.id,
                turns: state.turns,
                tool_calls: state.calls,
                usage: self.tracker.cumulative(),
            };
            (event, state.writer.is_some())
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
        // An abandoned tool can still report a terminal write error during shutdown.
        warnings.extend(self.warnings.lock().unwrap().drain(..));
        if let Some(manager) = &self.worktrees {
            warnings.extend(manager.take_warnings());
        }
        let active_cp = self.checkpoint_slot.read().unwrap().clone();
        // A deferred ID may already belong to another session. Its checkpoints
        // must survive a query-only exit or a failed first publication.
        if owns_session
            && let Some(checkpoint) = active_cp
            && let Err(error) =
                tokio::task::spawn_blocking(move || checkpoint.on_session_end()).await
        {
            warnings.push(format!("checkpoint shutdown task failed: {error}"));
        }
        // Deterministically release the session writer lock before returning even if
        // another thread is still dropping an Arc<Ledger> clone from Run::drop.
        let mut state = self.ledger.state.lock().unwrap();
        state.session_id = None;
        state.pending = None;
        drop(state.writer.take());
        warnings
    }
}
