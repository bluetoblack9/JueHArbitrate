use std::collections::BTreeSet;
use std::fmt;
use std::future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arbitrate_deepseek::Client;
use arbitrate_state::{memory::ProjectMemory, skill::SkillSet, skillstats::StatsWriter};

use crate::askuser;
use crate::bgjob;
use crate::callbacks::CostSink;
use crate::cancel::CancelSignal;
use crate::fsobserve::Store;
use crate::lspclient;
use crate::mcp;
use crate::mcpconfig;
use crate::mcptool;
use crate::registry::{Registry, RegistryError, Tool};
use crate::repeatguard::{RepeatGuard, with_repeat_guard};

use super::session_tasks::SessionTasks;
use super::{
    ask_user::AskUser, bash, edit::EditFile, fimcomplete::FimComplete, git::Git, grep::Grep,
    listdir::ListDir, memorytool, monitor::Monitor, plan, propose, read::ReadFile,
    references::References, skill, skillinstall, think, webfetch, websearch::WebSearch,
    write::WriteFile,
};

pub use super::skill::SkillSetSlot;
pub use super::snapshotter::CheckpointSlot;

const RESERVED: &[&str] = &[
    "agent",
    "enter_worktree",
    "exit_worktree",
    "schedule_wakeup",
];

/// Host-owned dynamic slots for resources that change across session resets or switches.
#[derive(Clone, Default)]
pub struct DynamicSessionSlots {
    pub checkpoint: Option<CheckpointSlot>,
    pub skills: Option<SkillSetSlot>,
}

/// Host-owned configuration with conservative defaults for a saved session.
pub struct SessionOptions<'a> {
    pub whitelist: &'a str,
    pub save: bool,
    pub read_max_lines: usize,
    pub read_whole_bytes: u64,
    pub webfetch: Option<webfetch::WebFetchOptions>,
    pub web_search: bool,
    pub auto_distill: bool,
}

impl Default for SessionOptions<'_> {
    fn default() -> Self {
        Self {
            whitelist: "",
            save: true,
            read_max_lines: 200,
            read_whole_bytes: 32 * 1024,
            webfetch: Some(webfetch::WebFetchOptions::default()),
            web_search: true,
            auto_distill: true,
        }
    }
}

/// The DeepSeek lane's request dependencies. Other lanes omit this bundle.
pub struct DeepSeekTools {
    pub client: Arc<Client>,
    pub cost: Option<Arc<dyn CostSink>>,
    pub fim_model: String,
    pub think_settings: Arc<think::SettingsFn>,
}

pub struct MemoryDependencies {
    pub project: Option<Arc<ProjectMemory>>,
    pub clock: memorytool::ClockFn,
    pub enqueue: Option<memorytool::EnqueueFn>,
}

/// Dependencies bound to a single session before tool assembly.
pub struct BuiltinDependencies {
    pub worktrees: Option<Arc<crate::worktree::Manager>>,
    pub ask_user: Arc<askuser::Policy>,
    pub proposal_sink: Arc<dyn propose::Sink>,
    pub proposal: propose::Options,
    pub plan: Arc<plan::Plan>,
    pub jobs: Arc<bgjob::Manager>,
    pub lsp: Arc<lspclient::Manager>,
    pub bash: bash::BashOptions,
    pub skills: Arc<SkillSet>,
    pub skill_stats: Option<(Arc<StatsWriter>, skill::EnvFn)>,
    pub skill_install: skillinstall::SkillInstallOptions,
    pub memory: MemoryDependencies,
    pub deepseek: Option<DeepSeekTools>,
}

/// Already authorized MCP configuration and its process limits.
pub struct McpOptions<'a> {
    pub config: &'a mcpconfig::Assembly,
    pub cwd: &'a Path,
    pub path_dirs: &'a [PathBuf],
    pub process_limits: mcp::Limits,
    pub discovery: mcptool::DiscoveryOptions,
}

#[derive(Debug)]
pub enum SessionToolError {
    FrozenRegistry,
    ReservedName(String),
    UnknownTools {
        unknown: Vec<String>,
        available: Vec<String>,
    },
    Registration(RegistryError),
    Discovery(mcptool::DiscoveryError),
}

impl fmt::Display for SessionToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrozenRegistry => f.write_str("session requires an unfrozen tool registry"),
            Self::ReservedName(name) => write!(f, "tool name {name:?} is reserved"),
            Self::UnknownTools { unknown, available } => write!(
                f,
                "-tools: unknown tool(s): {}\navailable tools: {}",
                unknown.join(", "),
                available.join(", "),
            ),
            Self::Registration(error) => error.fmt(f),
            Self::Discovery(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SessionToolError {}

/// The frozen tool registry plus the resources that the host closes at session end.
pub struct SessionTools {
    registry: Registry,
    mcp_section: String,
    startup_diagnostics: Vec<mcptool::Diagnostic>,
    mcp: mcptool::Session,
    jobs: Arc<bgjob::Manager>,
    lsp: Arc<lspclient::Manager>,
    plan: Arc<plan::Plan>,
    tasks: Arc<SessionTasks>,
}

impl SessionTools {
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn mcp_section(&self) -> &str {
        &self.mcp_section
    }

    pub fn startup_diagnostics(&self) -> &[mcptool::Diagnostic] {
        &self.startup_diagnostics
    }

    pub fn plan(&self) -> &plan::Plan {
        &self.plan
    }

    pub async fn shutdown(&self) -> Vec<String> {
        let ((), mcp, jobs, lsp) = tokio::join!(
            self.tasks.shutdown(),
            self.mcp.close(),
            self.jobs.shutdown(),
            self.lsp.shutdown(),
        );
        let mut warnings = self.tasks.take_reports();
        if let Err(error) = mcp {
            warnings.push(format!("MCP shutdown: {error}"));
        }
        warnings.extend(
            jobs.into_iter()
                .map(|(id, error)| format!("job {id}: {error}")),
        );
        warnings.extend(
            lsp.into_iter()
                .map(|(language, error)| format!("LSP {language}: {error}")),
        );
        warnings
    }
}

/// Registers all applicable tools, discovers MCP tools, applies the whitelist, and freezes the
/// session registry. The input registry is consumed to keep the frozen table under one owner.
pub async fn assemble_session(
    registry: Registry,
    deps: BuiltinDependencies,
    options: SessionOptions<'_>,
    mcp: Option<McpOptions<'_>>,
    cancel: &CancelSignal,
) -> Result<SessionTools, SessionToolError> {
    assemble_session_with_slots(
        registry,
        deps,
        DynamicSessionSlots::default(),
        options,
        mcp,
        cancel,
    )
    .await
}

/// Like [`assemble_session`], while allowing the host to wire dynamic session slots.
pub async fn assemble_session_with_slots(
    mut registry: Registry,
    mut deps: BuiltinDependencies,
    mut slots: DynamicSessionSlots,
    options: SessionOptions<'_>,
    mcp: Option<McpOptions<'_>>,
    cancel: &CancelSignal,
) -> Result<SessionTools, SessionToolError> {
    if registry.is_frozen() {
        return Err(SessionToolError::FrozenRegistry);
    }
    if let Some(name) = RESERVED.iter().find(|&&name| registry.contains(name)) {
        return Err(SessionToolError::ReservedName((*name).into()));
    }
    check_cancel(cancel)?;
    let jobs = deps.jobs.clone();
    let lsp = deps.lsp.clone();
    let plan = deps.plan.clone();
    if !options.save {
        deps.bash.checkpoint = None;
        deps.proposal.artifact_writer = None;
        deps.proposal.artifact_reporter = None;
        deps.skill_stats = None;
        slots.checkpoint = None;
    }
    let tasks = Arc::new(SessionTasks::default());
    let worktrees = deps.worktrees.is_some();
    register_builtins(&mut registry, deps, slots, &options, &tasks)
        .map_err(SessionToolError::Registration)?;
    let authorized_worktree_names: &[&str] = if worktrees {
        &[super::worktree::ENTER, super::worktree::EXIT]
    } else {
        &[]
    };
    let (discovery, mcp_section) = if let Some(mcp) = mcp {
        let discovery = mcptool::load_servers(
            &mut registry,
            mcp.config,
            cancel,
            mcp.discovery,
            |_, server| {
                let cwd = server.project_cwd().unwrap_or(mcp.cwd);
                future::ready(mcp::Client::start_server(
                    &server.entry,
                    cwd,
                    mcp.path_dirs,
                    mcp.process_limits,
                ))
            },
        )
        .await
        .map_err(SessionToolError::Discovery)?;
        let section = mcptool::prompt_section(&discovery.servers, mcp.config.prompt_enabled());
        (discovery, section)
    } else {
        (mcptool::Discovery::default(), String::new())
    };
    if let Err(error) = check_cancel(cancel)
        .and_then(|()| apply_whitelist(&mut registry, options.whitelist, authorized_worktree_names))
    {
        let _ = discovery.session.close().await;
        return Err(error);
    }
    registry.wire();
    Ok(SessionTools {
        registry,
        mcp_section,
        startup_diagnostics: discovery.diagnostics,
        mcp: discovery.session,
        jobs,
        lsp,
        plan,
        tasks,
    })
}

fn check_cancel(cancel: &CancelSignal) -> Result<(), SessionToolError> {
    if cancel.is_cancelled() {
        return Err(SessionToolError::Discovery(
            mcptool::DiscoveryError::Cancelled,
        ));
    }
    Ok(())
}

/// Validates every selection before filtering. Blank input keeps the full registry.
pub fn apply_tools_whitelist(registry: &mut Registry, raw: &str) -> Result<(), SessionToolError> {
    apply_whitelist(registry, raw, &[])
}

fn apply_whitelist(
    registry: &mut Registry,
    raw: &str,
    authorized_names: &[&str],
) -> Result<(), SessionToolError> {
    if registry.is_frozen() {
        return Err(SessionToolError::FrozenRegistry);
    }
    let names: BTreeSet<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    let unknown: Vec<String> = names
        .iter()
        .filter(|&&name| {
            (RESERVED.contains(&name) && !authorized_names.contains(&name))
                || !registry.contains(name)
        })
        .map(|&name| name.to_owned())
        .collect();
    if !unknown.is_empty() {
        return Err(SessionToolError::UnknownTools {
            unknown,
            available: registry.names(),
        });
    }
    registry.whitelist(&names.into_iter().collect::<Vec<_>>());
    Ok(())
}

fn register_builtins(
    registry: &mut Registry,
    deps: BuiltinDependencies,
    slots: DynamicSessionSlots,
    options: &SessionOptions<'_>,
    tasks: &Arc<SessionTasks>,
) -> Result<(), RegistryError> {
    if let Some(manager) = deps.worktrees {
        registry.register(Arc::new(
            super::worktree::EnterWorktree::new(manager.clone()).with_session_tasks(tasks.clone()),
        ))?;
        registry.register(Arc::new(
            super::worktree::ExitWorktree::new(manager).with_session_tasks(tasks.clone()),
        ))?;
    }
    let guard = Arc::new(RepeatGuard::new());
    let store = Arc::new(Store::new());
    let checkpoint = deps.bash.checkpoint.clone();
    let skill = match (slots.skills, deps.skill_stats) {
        (Some(slot), Some((writer, env))) => skill::Skill::with_stats_dynamic(slot, writer, env),
        (Some(slot), None) => skill::Skill::new_dynamic(slot),
        (None, Some((writer, env))) => skill::Skill::with_stats(deps.skills, writer, env),
        (None, None) => skill::Skill::new(deps.skills),
    };
    let mut write = WriteFile::new(store.clone(), checkpoint.clone());
    let mut edit = EditFile::new(store.clone(), checkpoint);
    let mut bash_tool = bash::Bash::new(deps.jobs.clone(), deps.bash);
    if let Some(slot) = slots.checkpoint {
        write = write.with_checkpoint_slot(slot.clone());
        edit = edit.with_checkpoint_slot(slot.clone());
        bash_tool = bash_tool.with_checkpoint_slot(slot);
    }
    let base: [Arc<dyn Tool>; 13] = [
        Arc::new(ReadFile::new(
            store,
            options.read_max_lines,
            options.read_whole_bytes,
        )),
        Arc::new(Grep),
        Arc::new(ListDir),
        Arc::new(write.with_session_tasks(tasks.clone())),
        Arc::new(edit.with_session_tasks(tasks.clone())),
        Arc::new(bash_tool.with_session_tasks(tasks.clone())),
        Arc::new(Monitor::new(deps.jobs)),
        Arc::new(Git::new()),
        Arc::new(AskUser::new(deps.ask_user.clone())),
        Arc::new(propose::Propose::new(
            deps.ask_user,
            deps.proposal_sink,
            deps.proposal,
        )),
        deps.plan,
        Arc::new(References::new(deps.lsp)),
        Arc::new(skill),
    ];
    for tool in base.into_iter().chain(
        skillinstall::SkillInstallTools::new(deps.skill_install)
            .with_session_tasks(tasks.clone())
            .into_tools(),
    ) {
        let tool = if matches!(tool.name(), "read" | "grep" | "list_dir" | "bash" | "git") {
            with_repeat_guard(tool, Some(guard.clone()))
        } else {
            tool
        };
        registry.register(tool)?;
    }
    if let Some(fetch) = &options.webfetch {
        registry.register(with_repeat_guard(
            Arc::new(webfetch::WebFetch::new(fetch.clone())),
            Some(guard.clone()),
        ))?;
    }
    let observe = deps.deepseek.is_some() && options.auto_distill;
    if let Some(deepseek) = deps.deepseek {
        if options.web_search {
            registry.register(with_repeat_guard(
                Arc::new(WebSearch::new(deepseek.client.clone(), deepseek.cost)),
                Some(guard),
            ))?;
        }
        registry.register(Arc::new(FimComplete::new(
            deepseek.client.clone(),
            deepseek.fim_model,
        )))?;
        registry.register(Arc::new(think::Think::new(
            deepseek.client,
            deepseek.think_settings,
        )))?;
    }
    for tool in memorytool::MemoryTools::new(
        deps.memory.project,
        deps.memory.clock,
        options.save,
        deps.memory.enqueue.filter(|_| observe),
    )
    .into_tools()
    {
        registry.register(tool)?;
    }
    Ok(())
}
