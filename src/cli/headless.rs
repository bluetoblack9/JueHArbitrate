use super::unattended::{self, Command};
use super::{
    args::Flags,
    benchmark::{self, workspace::Workspace},
    catalog::Refresh,
    fetchers::{GitSubprocessFetcher, HttpTarballFetcher},
    json_out,
    provider::{self, BuiltProvider},
    resume, rpc, setup, trust, vision,
};
use arbitrate_agent::{
    AgentConfig, Event, Lane,
    hooks::ProcessExecutor,
    hooksconfig::TrustPreview,
    memory_hook,
    session::{SessionBuilder, SessionStartError, Storage},
};
use arbitrate_core::{
    config::{self, Config},
    paths::{Paths, canonical_project_root},
    pricing, projectmd,
    types::format_hit_ratio,
};
use arbitrate_llm::opencatalog::CatalogClient;
use arbitrate_state::{
    atomic::{format_rfc3339_utc, unix_now_secs},
    checkpoint::{CheckpointConfig, CheckpointManager, CheckpointSink},
    memory::ProjectMemory,
    session::{Session, Store},
    skill,
    skillstats::StatsWriter,
    soul::Soul,
};
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource},
    permission::{Preference, Workflow},
    tools::{skill::Env, webfetch::WebFetchOptions},
};
use serde_json::json;
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}
fn enabled_value(value: Option<&str>) -> bool {
    value.is_some_and(|s| {
        matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        )
    })
}
fn enabled(name: &str) -> bool {
    enabled_value(env(name).as_deref())
}
fn describe(err: impl std::fmt::Display) -> String {
    err.to_string()
}

#[derive(Default)]
pub struct Warnings(Mutex<Vec<String>>);
impl Warnings {
    pub fn drain(&self) -> Vec<String> {
        self.0.lock().unwrap().drain(..).collect()
    }
}
impl CheckpointSink for Warnings {
    fn warn(&self, msg: &str) {
        self.0.lock().unwrap().push(msg.into())
    }
}

pub struct PendingResume {
    pub storage: Storage,
    pub model: String,
    pub yolo: bool,
    pub plan: bool,
    pub effort: String,
}

fn resolve_acp_store(paths: &Paths) -> Result<Store, String> {
    if let Ok(dir) = std::env::var(arbitrate_state::session::ENV_SESSIONS_DIR)
        && !dir.is_empty()
    {
        return Store::at(dir).map_err(describe);
    }
    Store::at(paths.sessions()).map_err(describe)
}

pub(super) fn preload_resume(
    flags: &Flags,
    paths: &Paths,
) -> Result<Option<PendingResume>, String> {
    let store = resolve_acp_store(paths)?;
    let id = if !flags.resume.is_empty() {
        flags.resume.clone()
    } else if flags.cont {
        store
            .latest_id()
            .map_err(describe)?
            .ok_or_else(|| format!("continue: no saved sessions in {}", store.dir().display()))?
    } else {
        return Ok(None);
    };
    let (storage, warnings) =
        resume::resume(&store, &id, !flags.no_save).map_err(|e| format!("resume {id}: {e}"))?;
    for warning in warnings {
        eprintln!("{warning}");
    }
    let loaded = match &storage {
        Storage::Save(w) => w.session(),
        Storage::Memory(Some(s)) => s,
        _ => return Err("missing resumed session".into()),
    };
    Ok(Some(PendingResume {
        model: loaded.model.clone(),
        yolo: loaded.yolo,
        plan: loaded.plan,
        effort: loaded.effort.clone(),
        storage,
    }))
}

#[allow(clippy::too_many_arguments)]
pub async fn start_acp_runtime(
    base_flags: &Flags,
    paths: &Paths,
    cfg: &Config,
    cwd: &Path,
    lane: Lane,
    label: String,
    model: &str,
    acp_yolo: bool,
    pending_resume: Option<PendingResume>,
    host: &Host,
    cancel: &CancelSignal,
) -> Result<(arbitrate_agent::session::SessionRuntime, Arc<Warnings>), String> {
    let mut flags = base_flags.clone();
    let explicit_plan = base_flags.plan;
    let (storage, effort) = if let Some(resumed) = pending_resume {
        flags.yolo |= resumed.yolo;
        flags.plan |= resumed.plan;
        (resumed.storage, resumed.effort)
    } else if flags.no_save {
        (Storage::Memory(None), String::from("max"))
    } else {
        let store = resolve_acp_store(paths)?;
        let mut session = Session::new(model, &cwd.to_string_lossy(), "", flags.yolo, flags.plan)
            .map_err(describe)?;
        session.effort = String::from("max");
        (Storage::Create { store, session }, String::from("max"))
    };
    let mut config = AgentConfig::new(lane, model);
    config.effort = effort;
    config.suggest = false;
    config.max_turns = flags.max_turns;
    config.max_tokens = flags.max_tokens;
    config.auto_continue = flags.auto_continue;
    config.safety_level = cfg.safety_check_level().into();
    let pref = if flags.yolo || acp_yolo {
        Preference::Yolo
    } else {
        Preference::Deny
    };
    let warnings = Arc::new(Warnings::default());
    let mut builder = SessionBuilder::new(
        paths,
        cwd,
        config,
        pref,
        &format_rfc3339_utc(unix_now_secs())[..10],
    )?;
    if acp_yolo {
        builder.persisted_yolo = Some(flags.yolo);
        builder.bash.command_guard = Some(arbitrate_agent::autopilot::guard::command_guard());
    }
    if flags.plan {
        builder.policy.set_workflow(Workflow::PlanAnalyze);
    }
    if let Some(executor) = &host.hook_executor {
        builder.executor = Arc::clone(executor);
    }
    builder.explicit_plan = explicit_plan;
    if !flags.no_save {
        builder.routes = provider::subagent_routes(
            &flags,
            cfg,
            &env,
            &builder.config.lane,
            host.endpoint.clone(),
        );
    }
    builder.options.whitelist = &flags.tools;
    // Unconditionally keep builder.approve = None so ACP never steals stdin even in a TTY.
    builder.approve = None;
    attach_context(&mut builder, cwd, &flags, cfg);
    attach_writers(
        &mut builder,
        &storage,
        cwd,
        flags.keep_checkpoints,
        label,
        Arc::clone(&warnings),
    );
    builder.on_subagent_diagnostic = Some(Arc::new(|message| eprintln!("{message}")));
    let runtime = builder
        .start_detailed(storage, cancel)
        .await
        .map_err(|e| e.to_string())?;
    for message in &runtime.diagnostics {
        eprintln!("{message}");
    }
    if !flags.no_save
        && let Some(manager) = &runtime.worktrees
    {
        for warning in worktree_startup_gc(
            manager,
            cancel,
            host.worktree_gc_timeout.unwrap_or(Duration::from_secs(5)),
        )
        .await
        {
            eprintln!("{warning}");
        }
    }
    if !cancel.is_cancelled()
        && !flags.no_save
        && let Some(subagents) = &runtime.subagents
    {
        if let Some(store) = runtime.store() {
            match subagents.reconcile_orphans(store).await {
                Ok(outcome) => {
                    for diag in outcome.diagnostics {
                        eprintln!("subagent: orphan recover: {diag}");
                    }
                }
                Err(err) => eprintln!("subagent: orphan recover: {err}"),
            }
        }
        match subagents.recover_notices().await {
            Ok(n) if n > 0 => {
                eprintln!(
                    "subagent: {n} background notice(s) from a prior session — delivered on your next message"
                );
            }
            Ok(_) => {}
            Err(err) => eprintln!("subagent: notice recover: {err}"),
        }
    }
    Ok((runtime, warnings))
}

pub type Notifier = Arc<
    dyn Fn(
            arbitrate_agent::Notification,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
>;

/// Overrides for embedded hosts. Production uses the selected provider's endpoint.
#[derive(Default)]
pub struct Host {
    pub notifier: Option<Notifier>,
    pub cron_options: Option<arbitrate_tools::routines::tick::TickOptions>,
    /// Embedded terminal input. The executable always uses the native terminal.
    pub terminal_script: Option<Vec<String>>,
    pub endpoint: Option<reqwest::Url>,
    pub catalog: Option<CatalogClient>,
    pub terminal: Option<bool>,
    pub hook_executor: Option<Arc<dyn ProcessExecutor>>,
    /// Optional total budget for the two startup worktree cleanup passes.
    pub worktree_gc_timeout: Option<Duration>,
}

async fn drive_signals(
    done: tokio::sync::oneshot::Receiver<()>,
    mut wait_signal: impl AsyncFnMut() -> Option<i32>,
    on_first: impl FnOnce(),
    on_second: impl FnOnce(i32),
) {
    tokio::pin!(done);
    let first = tokio::select! {
        code = wait_signal() => code,
        _ = &mut done => return,
    };
    if first.is_none() {
        return;
    }
    on_first();
    tokio::select! {
        code = wait_signal() => {
            if let Some(code) = code {
                on_second(code);
            }
        }
        _ = &mut done => {}
    }
}

pub async fn run(flags: Flags) -> i32 {
    run_host(flags, Host::default()).await
}

pub(super) async fn run_host(flags: Flags, host: Host) -> i32 {
    signal_scope(|source| async move { run_with(flags, host, &source).await })
        .await
        .unwrap_or_else(super::fail)
}

pub(super) async fn signal_scope<T, F: Future<Output = T>>(
    action: impl FnOnce(Arc<CancelSource>) -> F,
) -> Result<T, String> {
    // The synchronous project approval callback may be waiting for stdin.
    // Run the signal driver independently of the current-thread agent runtime.
    let (source, _) = CancelSource::new();
    let source = Arc::new(source);
    let watcher = source.clone();
    let (stop, done) = tokio::sync::oneshot::channel();
    let (ready, started) = std::sync::mpsc::sync_channel(1);
    let force_exit = |code| {
        arbitrate_tui::terminal::restore_terminal_best_effort();
        std::process::exit(code)
    };
    let thread = std::thread::spawn(move || -> io::Result<()> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async move {
            #[cfg(unix)]
            let (mut interrupt, mut term) = (
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?,
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?,
            );
            #[cfg(windows)]
            let mut interrupt = tokio::signal::windows::ctrl_c()?;
            let _ = ready.send(());
            #[cfg(unix)]
            drive_signals(
                done,
                async || {
                    tokio::select! {
                        r = interrupt.recv() => r.map(|()| 130),
                        r = term.recv() => r.map(|()| 143),
                    }
                },
                || watcher.cancel(),
                force_exit,
            )
            .await;
            #[cfg(windows)]
            drive_signals(
                done,
                async || interrupt.recv().await.map(|()| 130),
                || watcher.cancel(),
                force_exit,
            )
            .await;
            Ok(())
        })
    });
    let result = if started.recv().is_ok() {
        Ok(action(source).await)
    } else {
        Err("signal listener failed to start".into())
    };
    let _ = stop.send(());
    match thread.join() {
        Ok(Ok(())) => result,
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("signal listener failed".into()),
    }
}

pub async fn run_with(mut flags: Flags, host: Host, source: &CancelSource) -> i32 {
    let cancel = &source.signal();
    let tty = host.terminal.unwrap_or_else(|| io::stdin().is_terminal());
    let paths = match Paths::resolve() {
        Ok(p) => p,
        Err(e) => return super::fail(e),
    };
    if super::is_acp_lane(&flags) {
        let (env_provider, env_model) =
            arbitrate_surfaces::acp::headless::provider_model_from_env(env);
        if flags.provider.is_empty() && !env_provider.is_empty() {
            flags.provider = env_provider;
        }
        if flags.model.is_empty() && !env_model.is_empty() {
            flags.model = env_model;
        }
    }
    let path = paths.root().join(config::FILENAME);
    let mut cfg = config::load_from(&path);
    if !super::uses_headless(&flags, tty) {
        if !flags.no_save
            && flags.provider.is_empty()
            && cfg.as_ref().is_ok_and(|c| setup::needed(c, &env))
        {
            let read = || {
                trust::input(cancel, true)
                    .ok()
                    .filter(|line| !line.is_empty())
            };
            if let Err(e) = setup::wizard(&path, read, &mut io::stderr(), |key| {
                setup::ping(key, cancel.clone(), host.endpoint.clone())
            })
            .await
            {
                return super::fail(e);
            }
        }
        if host.terminal_script.is_none()
            && cfg.is_ok()
            && let Err(e) = super::pathprompt::maybe_windows_path_prompt(&flags, tty, &path, || {
                cancel.is_cancelled()
            })
        {
            return super::fail(e);
        }
        cfg = config::load_from(&path);
    }
    let cfg = cfg.unwrap_or_else(|_| {
        eprintln!("arbitrate: configuration unavailable, push notifications disabled");
        Config::default()
    });
    let built = match provider::build(&flags, &cfg, &env, host.endpoint.clone()) {
        Ok(b) => b,
        Err(e) => return super::fail(e),
    };
    let benchmarking = super::benchmark_selected(&flags);
    if (flags.dream || benchmarking)
        && (!flags.resume.is_empty() || flags.cont)
        && let Err(error) = validate_resume(&mut flags)
    {
        return super::fail(error);
    }
    if flags.dream {
        let Lane::DeepSeek(client) = built.lane else {
            return super::fail("-dream requires a DeepSeek API key");
        };
        return match super::dream::run(&paths, client, flags.dream_write, cancel).await {
            Ok(()) => 0,
            Err(error) => super::fail(error),
        };
    }
    let workspace = if benchmarking {
        let caller = match std::env::current_dir() {
            Ok(cwd) => cwd,
            Err(e) => return super::fail(e),
        };
        match Workspace::prepare(&caller, &flags.benchmark, cancel).await {
            Ok(ws) => Some(ws),
            Err(e) => return super::fail(e),
        }
    } else {
        None
    };
    let request = if rpc::selected(&flags) || benchmarking {
        None
    } else {
        match unattended::Request::validate(&flags, &built.lane, cancel).await {
            Ok(request) => request,
            Err(error) => return super::fail(error),
        }
    };
    let refresh = Refresh::start(
        &paths,
        built.catalog_key.clone(),
        !flags.no_save,
        host.catalog.clone(),
    );
    let result = execute(
        flags,
        tty,
        &paths,
        cfg,
        (built, request, workspace.as_ref()),
        source,
        host,
    )
    .await;
    if let Some(task) = refresh {
        task.finish().await;
    }
    if let Some(ws) = workspace
        && let Err(error) = ws.close()
    {
        return super::fail(match result {
            Err(cause) => format!("{cause}; {error}"),
            Ok(_) => error,
        });
    }
    match result {
        Ok(code) => code,
        Err(e) => super::fail(e),
    }
}

fn resume_id(flags: &Flags, store: &Store) -> Result<Option<String>, String> {
    Ok(if !flags.resume.is_empty() {
        Some(flags.resume.clone())
    } else if flags.cont {
        Some(
            store.latest_id().map_err(describe)?.ok_or_else(|| {
                format!("continue: no saved sessions in {}", store.dir().display())
            })?,
        )
    } else {
        None
    })
}

// Pin -continue before preparing a checkout. The writer still checks the
// committed prefix under its own exclusive lock at session startup.
fn validate_resume(flags: &mut Flags) -> Result<(), String> {
    let store = Store::resolve().map_err(describe)?;
    if let Some(id) = resume_id(flags, &store)? {
        let (_, warnings) =
            resume::resume(&store, &id, false).map_err(|e| format!("resume {id}: {e}"))?;
        if flags.dream {
            for warning in warnings {
                eprintln!("{warning}");
            }
        }
        flags.resume = id;
    }
    Ok(())
}

fn storage(flags: &mut Flags, default: &str, cwd: &Path) -> Result<(Storage, String), String> {
    let store = Store::resolve().map_err(describe)?;
    let id = resume_id(flags, &store)?;
    let mut effort = String::from("max");
    let resumed = if let Some(id) = id {
        let (storage, warnings) =
            resume::resume(&store, &id, !flags.no_save).map_err(|e| format!("resume {id}: {e}"))?;
        for warning in warnings {
            eprintln!("{warning}")
        }
        let loaded = match &storage {
            Storage::Save(w) => w.session(),
            Storage::Memory(Some(s)) => s,
            _ => return Err("missing resumed session".into()),
        };
        if flags.model.is_empty() {
            flags.model.clone_from(&loaded.model)
        }
        flags.yolo |= loaded.yolo;
        flags.plan |= loaded.plan;
        if flags.no_save && (rpc::selected(flags) || super::benchmark_selected(flags)) {
            // This lane inherits the selected settings, but starts a fresh transcript.
            Some(Storage::Memory(None))
        } else {
            effort.clone_from(&loaded.effort);
            Some(storage)
        }
    } else {
        None
    };
    if flags.model.is_empty() {
        flags.model = default.into()
    }
    let storage = if let Some(s) = resumed {
        s
    } else if flags.no_save {
        Storage::Memory(None)
    } else {
        let mut session = Session::new(
            &flags.model,
            &cwd.to_string_lossy(),
            "",
            flags.yolo,
            flags.plan,
        )
        .map_err(describe)?;
        session.effort.clone_from(&effort);
        Storage::Create { store, session }
    };
    Ok((storage, effort))
}

fn attach_context(builder: &mut SessionBuilder<'_>, cwd: &Path, flags: &Flags, cfg: &Config) {
    let paths = builder.paths;
    if !flags.no_project_md {
        match projectmd::load(&cwd.to_string_lossy()) {
            Ok(instructions) => {
                if instructions.truncate {
                    eprintln!(
                        "project-md: truncated {} ({} bytes)",
                        instructions.path, instructions.bytes
                    )
                }
                builder.project_section = instructions.section();
            }
            Err(err) => eprintln!("project-md: {err}"),
        }
    }
    let (skills, stats) = skill::load(&skill::LoadOptions {
        project_dir: Some(cwd.to_owned()),
        user_skills_dir: Some(paths.user_skills()),
    });
    for error in stats.errors {
        eprintln!("skills: {error}")
    }
    builder.skills = Arc::new(skills);
    let project = if flags.no_save {
        ProjectMemory::load_read_only(paths, cwd)
    } else {
        ProjectMemory::load_or_create(paths, cwd, unix_now_secs()).map(Some)
    };
    match project {
        Ok(p) => builder.memory.project = p.map(Arc::new),
        Err(err) => eprintln!("memory: {err}"),
    }
    match Soul::load_from_paths(paths) {
        Ok(s) => builder.memory.soul = Some(Arc::new(s)),
        Err(err) => eprintln!("soul: {err}"),
    }
    builder.memory.observe_max =
        memory_hook::observe_max_from(env(memory_hook::ENV_OBSERVE_MAX).as_deref());
    builder.memory.auto_distill =
        memory_hook::auto_distill_enabled_from(env(memory_hook::ENV_AUTO_DISTILL).as_deref());
    builder.options.auto_distill = builder.memory.auto_distill;
    builder.options.read_max_lines = cfg.read_max_limit().try_into().unwrap_or(usize::MAX);
    builder.options.read_whole_bytes = cfg.read_whole_read_bytes().try_into().unwrap_or(u64::MAX);
    builder.options.webfetch = (!enabled("SEEK_NO_WEBFETCH")).then(|| WebFetchOptions {
        allow_http: enabled("SEEK_WEBFETCH_ALLOW_HTTP"),
        ..Default::default()
    });
    builder.options.web_search = !enabled("SEEK_NO_WEBSEARCH");
    builder.skill_install.tarball_fetcher = Some(Arc::new(HttpTarballFetcher::default()));
    builder.skill_install.git_fetcher = Some(Arc::new(GitSubprocessFetcher));
    builder
        .bash
        .env_passthrough
        .clone_from(&cfg.bash_env_passthrough);
}

fn attach_writers(
    builder: &mut SessionBuilder<'_>,
    storage: &Storage,
    cwd: &Path,
    keep: bool,
    label: String,
    warnings: Arc<Warnings>,
) {
    let id = match storage {
        Storage::Create { session, .. } => session.id.clone(),
        Storage::Save(w) => w.id().to_owned(),
        Storage::Memory(_) => return,
    };
    let paths = builder.paths;
    builder.config.checkpoint = Some(Arc::new(CheckpointManager::new(CheckpointConfig {
        root: paths.root().to_owned(),
        session_id: id.clone(),
        project_abs: cwd.to_owned(),
        cwd: cwd.to_owned(),
        keep_on_exit: keep,
        sink: Some(warnings),
        git: None,
        clock: None,
    })));
    let model = builder.config.model.clone();
    let project_id = builder
        .memory
        .project
        .as_ref()
        .map(|p| p.id().to_owned())
        .unwrap_or_default();
    builder.skill_stats = Some((
        Arc::new(StatsWriter::new(paths.user_skill_stats())),
        Arc::new(move || Env {
            ts: unix_now_secs(),
            session_id: id.clone(),
            model: model.clone(),
            provider: label.clone(),
            project_id: project_id.clone(),
        }),
    ));
}

async fn execute(
    mut flags: Flags,
    tty: bool,
    paths: &Paths,
    cfg: Config,
    (built, request, workspace): (
        BuiltProvider,
        Option<unattended::Request>,
        Option<&Workspace>,
    ),
    source: &CancelSource,
    host: Host,
) -> Result<i32, String> {
    let cancel = &source.signal();
    if super::is_acp_lane(&flags) {
        let open_code_rows = built
            .catalog_key
            .as_ref()
            .map(|_| arbitrate_llm::opencatalog::Catalogue::new().rows());
        return super::acp::run(
            flags,
            paths,
            &cfg,
            built,
            open_code_rows.as_deref(),
            host,
            cancel,
        )
        .await;
    }
    let interactive = !super::uses_headless(&flags, tty);
    let is_rpc = rpc::selected(&flags);
    let ordinary = !is_rpc && request.is_none() && workspace.is_none();
    if ordinary && flags.prompt.is_empty() && !tty {
        flags.prompt = trust::input(cancel, false).map_err(describe)?
    }
    if ordinary && !interactive && flags.prompt.is_empty() {
        return Err("empty prompt (pass -p or pipe text on stdin)".into());
    }
    let cwd =
        canonical_project_root(&std::env::current_dir().map_err(describe)?).map_err(describe)?;
    let explicit_plan = flags.plan;
    let (storage, effort) = storage(&mut flags, built.model, &cwd)?;
    let scratch = workspace.map(|ws| Paths::from_root(ws.state_root()));
    let cwd = workspace.map(|ws| ws.cwd().to_owned()).unwrap_or(cwd);
    let suggest = ordinary
        && !flags.no_suggest
        && cfg.suggest_reply_enabled()
        && matches!(built.lane, Lane::DeepSeek(_));
    let mut config = AgentConfig::new(built.lane, &flags.model);
    config.effort = effort;
    config.suggest = suggest;
    config.max_turns = flags.max_turns;
    config.max_tokens = flags.max_tokens;
    config.auto_continue = flags.auto_continue;
    config.safety_level = cfg.safety_check_level().into();
    let pref = if request.is_some() || workspace.is_some() || flags.yolo {
        Preference::Yolo
    } else if interactive {
        Preference::Ask
    } else {
        Preference::Deny
    };
    let warnings = Arc::new(Warnings::default());
    let mut approve = |preview: TrustPreview<'_>| trust::approve(preview, cancel);
    let mut builder = SessionBuilder::new(
        scratch.as_ref().unwrap_or(paths),
        &cwd,
        config,
        pref,
        &format_rfc3339_utc(unix_now_secs())[..10],
    )?;
    if let Some(request) = &request {
        builder.persisted_yolo = Some(flags.yolo);
        match request.command {
            Command::Goal => {
                builder.parent_command_guard =
                    Some(arbitrate_agent::autopilot::guard::command_guard())
            }
            Command::Autopilot => {
                builder.autopilot = true;
                builder.max_subagents = builder
                    .max_subagents
                    .max(arbitrate_agent::autopilot::DEFAULT_MAX_CONCURRENT);
            }
        }
    }
    if flags.plan {
        builder.policy.set_workflow(Workflow::PlanAnalyze)
    }
    if let Some(executor) = host.hook_executor {
        builder.executor = executor;
    }
    builder.explicit_plan = explicit_plan;
    builder.defer_rpc_commits = is_rpc;
    if !flags.no_save && workspace.is_none() {
        builder.routes = provider::subagent_routes(
            &flags,
            &cfg,
            &env,
            &builder.config.lane,
            host.endpoint.clone(),
        );
    }
    builder.options.whitelist = &flags.tools;
    if ordinary && tty && !flags.json && !flags.no_save {
        builder.approve = Some(&mut approve)
    }
    attach_context(&mut builder, &cwd, &flags, &cfg);
    if let Some(ws) = workspace {
        builder.persisted_yolo = Some(flags.yolo);
        builder.isolate_benchmark(ws.command_guard())?;
    } else {
        attach_writers(
            &mut builder,
            &storage,
            &cwd,
            flags.keep_checkpoints,
            built.label.clone(),
            warnings.clone(),
        );
    }
    let channels = if interactive {
        Some(super::tui_host::Channels::install(
            &mut builder,
            cancel.clone(),
            warnings.clone(),
        ))
    } else {
        builder.on_subagent_diagnostic = Some(Arc::new(|message| eprintln!("{message}")));
        None
    };
    let mut runtime = match builder.start_detailed(storage, cancel).await {
        Ok(runtime) => runtime,
        Err(SessionStartError::UnknownTools(e)) => {
            eprintln!("{e}");
            return Ok(2);
        }
        Err(e) => return Err(e.to_string()),
    };
    for message in &runtime.diagnostics {
        eprintln!("{message}")
    }
    if !flags.no_save
        && let Some(manager) = &runtime.worktrees
    {
        for warning in worktree_startup_gc(
            manager,
            cancel,
            host.worktree_gc_timeout.unwrap_or(Duration::from_secs(5)),
        )
        .await
        {
            eprintln!("{warning}");
        }
    }
    if !cancel.is_cancelled()
        && !flags.no_save
        && let Some(subagents) = &runtime.subagents
    {
        if let Some(store) = runtime.store() {
            match subagents.reconcile_orphans(store).await {
                Ok(outcome) => {
                    for diag in outcome.diagnostics {
                        eprintln!("subagent: orphan recover: {diag}");
                    }
                }
                Err(err) => eprintln!("subagent: orphan recover: {err}"),
            }
        }
        match subagents.recover_notices().await {
            Ok(n) if n > 0 => {
                eprintln!(
                    "subagent: {n} background notice(s) from a prior session — delivered on your next message"
                );
            }
            Ok(_) => {}
            Err(err) => eprintln!("subagent: notice recover: {err}"),
        }
    }
    let push = arbitrate_tools::routines::webhook::PushService::new(&cfg.push_webhooks);
    let notifier = host.notifier.or_else(|| {
        push.as_ref()
            .map(|service| super::cron_host::notifier(service, cancel))
    });
    let enabled = !cancel.is_cancelled()
        && !flags.no_save
        && !flags.no_cron_tick
        && !matches!(
            request.as_ref().map(|r| r.command),
            Some(Command::Autopilot)
        );
    let startup = enabled
        .then(|| super::cron_host::Startup::start(paths, cancel, host.cron_options, push.as_ref()));
    let result = async {
        if cancel.is_cancelled() || request.is_some() || is_rpc || workspace.is_some() {
            let result = if let Some(ws) = workspace {
                benchmark::run(&runtime, ws.preset, &flags.benchmark_out, cancel).await
            } else {
                match request {
                    None if is_rpc && !cancel.is_cancelled() => {
                        rpc::run(&runtime, &flags, cancel).await
                    }
                    Some(request) if !cancel.is_cancelled() => {
                        request.run(&runtime, cancel, notifier).await
                    }
                    _ => Err("session start cancelled".into()),
                }
            };
            for warning in runtime.shutdown().await {
                eprintln!("{warning}");
            }
            for warning in warnings.0.lock().unwrap().drain(..) {
                eprintln!("{warning}");
            }
            return result.map(|()| 0);
        }
        if let Some(channels) = channels {
            let options = super::tui_host::Options {
                cron_store: (!flags.no_save).then(|| super::cron_host::store(paths)),
                notifier,
                session_notify_seconds: cfg.session_notify_seconds_or_default(),
                root: paths.root().to_owned(),
                cwd,
                provider: built.label,
                catalog_key: built.catalog_key,
                catalog: host.catalog,
                script: host.terminal_script,
                no_save: flags.no_save,
                keep: flags.keep_checkpoints,
                theme: flags.theme,
                resumed: flags.cont || !flags.resume.is_empty(),
                suggest,
                warnings: warnings.clone(),
            };
            arbitrate_core::i18n::set_default(Some(arbitrate_core::i18n::Bundle::new(
                &arbitrate_core::i18n::resolve(&cfg.language),
            )));
            let result = super::tui_host::run(options, runtime, channels).await;
            for warning in warnings.0.lock().unwrap().drain(..) {
                eprintln!("{warning}")
            }
            return result.map(|()| 0);
        }
        let dir = paths.project_assets(&cwd);
        let (text, images) = vision::route(
            &cwd,
            (!flags.no_save).then_some(dir.as_path()),
            &flags.model,
            &flags.prompt,
        );
        let (text, files) = runtime.router.route_into(cancel, &flags.prompt, text).await;
        flags.plan = runtime.bridge.policy.workflow() != Workflow::None;
        let result = drive(
            io::stdout(),
            runtime.agent.model(),
            &runtime.id,
            &runtime.tracker,
            &flags,
            source,
            || {
                runtime
                    .agent
                    .prompt_files(&text, images, files, cancel.clone())
            },
        )
        .await;
        runtime.agent.wait_idle().await;
        if result.is_ok() && suggest && !cancel.is_cancelled() {
            let (deadline, child) = cancel.child();
            let timer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(10)).await;
                deadline.cancel()
            });
            if let Err(e) = runtime.agent.predict_next(&child).await {
                eprintln!("suggest: {e}")
            }
            timer.abort();
        }
        for warning in runtime.shutdown().await {
            eprintln!("{warning}")
        }
        for warning in warnings.0.lock().unwrap().drain(..) {
            eprintln!("{warning}")
        }
        result.map(|()| 0)
    }
    .await;
    if let Some(startup) = startup {
        startup.finish().await;
    }
    result
}

async fn worktree_startup_gc(
    manager: &arbitrate_tools::worktree::Manager,
    cancel: &CancelSignal,
    budget: Duration,
) -> Vec<String> {
    let (deadline, signal) = cancel.child();
    let cleanup = manager.startup_gc(&signal);
    tokio::pin!(cleanup);
    tokio::select! {
        biased;
        () = cancel.cancelled() => cleanup.await,
        warnings = &mut cleanup => warnings,
        () = tokio::time::sleep(budget) => {
            deadline.cancel();
            let mut warnings = cleanup.await;
            warnings.push("worktree: startup cleanup timed out".into());
            warnings
        }
    }
}

fn progress(out: &mut impl Write, event: &Event) -> io::Result<()> {
    match event {
        Event::MessageDelta {
            reasoning: true,
            delta,
        } => eprint!("\x1b[2m{delta}\x1b[0m"),
        Event::MessageDelta { delta, .. } => {
            out.write_all(delta.as_bytes())?;
            out.flush()?;
        }
        Event::ToolExecStart { name, args, .. } => {
            let mut size = args.len().min(200);
            while !args.is_char_boundary(size) {
                size -= 1
            }
            let suffix = if size < args.len() { "…" } else { "" };
            eprintln!("\n\x1b[36m[tool] → {name} {}{suffix}\x1b[0m", &args[..size]);
        }
        Event::ToolExecEnd {
            name,
            err: Some(err),
            ..
        } => eprintln!("\x1b[31m[tool] ← {name} ERROR: {err}\x1b[0m"),
        Event::ToolExecEnd { name, result, .. } => {
            eprintln!("\x1b[36m[tool] ← {name} ({} bytes)\x1b[0m", result.len())
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrate_core::cache::Tracker;
    use tokio::sync::mpsc;
    #[tokio::test]
    async fn prompt_failure_and_missing_terminal_have_one_error_after_start() {
        for fail in [true, false] {
            let mut out = Vec::new();
            let flags = Flags::parse(&["-json".into()]).unwrap();
            let (source, _) = CancelSource::new();
            let result = drive(
                &mut out,
                "model",
                "id",
                &Tracker::new(),
                &flags,
                &source,
                || {
                    if fail {
                        Err("failed".into())
                    } else {
                        Ok(mpsc::channel(1).1)
                    }
                },
            )
            .await;
            let lines = std::str::from_utf8(&out)
                .unwrap()
                .lines()
                .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                lines,
                [
                    json!({"type":"agent_start","model":"model"}),
                    json!({"type":"error","error":result.unwrap_err()})
                ]
            );
        }
    }

    #[tokio::test]
    async fn broken_stdout_cancels_without_abandoning_the_bounded_receiver() {
        struct BrokenAfterStart(bool);
        impl Write for BrokenAfterStart {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                if std::mem::replace(&mut self.0, true) {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                Ok(())
            }
        }
        let (source, signal) = CancelSource::new();
        let flags = Flags::parse(&["-json".into()]).unwrap();
        let (tx, rx) = mpsc::channel(1);
        let producer = tokio::spawn(async move {
            tx.send(Event::TurnStart { index: 0 }).await.unwrap();
            signal.cancelled().await;
            for index in 1..4 {
                tx.send(Event::TurnStart { index }).await.unwrap();
            }
        });
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            drive(
                BrokenAfterStart(false),
                "model",
                "id",
                &Tracker::new(),
                &flags,
                &source,
                || Ok(rx),
            ),
        )
        .await
        .unwrap();
        assert!(result.unwrap_err().starts_with("stdout:"));
        producer.await.unwrap();
    }

    #[test]
    fn enabled_value_parses_truthy_falsy_and_trimmed_strings() {
        for truthy in ["1", "true", "yes", "on", "TRUE", "Yes", "ON", "  yes  "] {
            assert!(enabled_value(Some(truthy)), "{truthy:?} must be true");
        }
        for falsy in ["", "0", "false", "no", "off", "FALSE", " ", "bogus"] {
            assert!(!enabled_value(Some(falsy)), "{falsy:?} must be false");
        }
        assert!(!enabled_value(None));
    }

    #[tokio::test]
    async fn signal_driver_cancels_on_first_and_forces_exit_on_second() {
        // 1. Normal completion invokes neither handler.
        let (stop, done) = tokio::sync::oneshot::channel();
        let (_tx, mut rx) = tokio::sync::mpsc::channel::<i32>(2);
        let mut first = false;
        let mut second = None;
        stop.send(()).unwrap();
        drive_signals(
            done,
            async || rx.recv().await,
            || first = true,
            |code| second = Some(code),
        )
        .await;
        assert!(!first && second.is_none());

        // 2. First signal cancels, then graceful shutdown completes without forcing exit.
        let (stop, done) = tokio::sync::oneshot::channel();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<i32>(2);
        tx.send(130).await.unwrap();
        let mut stop = Some(stop);
        let mut first = false;
        let mut second = None;
        drive_signals(
            done,
            async || rx.recv().await,
            || {
                first = true;
                stop.take().unwrap().send(()).unwrap();
            },
            |code| second = Some(code),
        )
        .await;
        assert!(first && second.is_none());

        // 3. Second signal during shutdown triggers immediate forced exit with its code.
        let (_stop, done) = tokio::sync::oneshot::channel();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<i32>(2);
        tx.send(130).await.unwrap();
        tx.send(143).await.unwrap();
        let mut first = false;
        let mut second = None;
        drive_signals(
            done,
            async || rx.recv().await,
            || first = true,
            |code| second = Some(code),
        )
        .await;
        assert!(first && second == Some(143));
    }
}

async fn drive(
    mut out: impl Write,
    model: &str,
    id: &str,
    tracker: &arbitrate_core::cache::Tracker,
    flags: &Flags,
    source: &CancelSource,
    start: impl FnOnce() -> Result<tokio::sync::mpsc::Receiver<Event>, String>,
) -> Result<(), String> {
    let now = unix_now_secs();
    let tier = pricing::tier_label(pricing::current_tier(now));
    let session = (!flags.no_save).then_some(id);
    let output_failed = |error: io::Error| {
        source.cancel();
        format!("stdout: {error}")
    };
    if flags.json {
        json_out::emit(&mut out, json!({"type":"agent_start","model":model}))
            .map_err(output_failed)?;
    } else {
        let (next, when) = pricing::next_transition(now);
        let at = format_rfc3339_utc(when + 8 * 3600);
        eprintln!(
            "\x1b[2mtier: {tier} → next {} at {} CST\x1b[0m",
            pricing::tier_label(next),
            at[..16].replace('T', " ")
        );
    }
    let before = Instant::now();
    let mut first = None;
    let mut terminal = None;
    let mut failure = None;
    match start() {
        Err(err) => failure = Some(err),
        Ok(mut events) => {
            // Continue draining on every failure so the producer can commit and shut down.
            while let Some(event) = events.recv().await {
                if failure.is_some() || terminal.is_some() {
                    continue;
                }
                match &event {
                    Event::ErrorEvent { err } => {
                        failure = Some(err.to_string());
                        continue;
                    }
                    Event::AgentEnd {
                        turns, tool_calls, ..
                    } => terminal = Some((*turns, *tool_calls)),
                    Event::MessageDelta { .. } => {
                        first.get_or_insert_with(|| before.elapsed());
                    }
                    _ => {}
                }
                let written = if flags.json {
                    json_out::project(&event, tracker.cumulative(), session)
                        .map_or(Ok(()), |row| json_out::emit(&mut out, row))
                } else {
                    progress(&mut out, &event)
                };
                if let Err(error) = written {
                    let message = output_failed(error);
                    while events.recv().await.is_some() {}
                    return Err(message);
                }
            }
        }
    }
    if !flags.json {
        writeln!(out)
            .and_then(|_| out.flush())
            .map_err(output_failed)?;
    }
    let Some((turns, calls)) = terminal else {
        let error =
            failure.unwrap_or_else(|| "agent stream closed without a terminal event".into());
        if flags.json {
            json_out::emit(&mut out, json!({"type":"error","error":error}))
                .map_err(output_failed)?;
        }
        return Err(error);
    };
    if !flags.json {
        let usage = tracker.cumulative();
        eprintln!("\n--- arbitrate stats ---");
        eprintln!(
            "yolo:         {}\nplan:         {}\nmodel:        {}\ntier:         {tier}",
            flags.yolo, flags.plan, model
        );
        eprintln!("turns:        {turns}\ntool calls:   {calls}");
        eprintln!(
            "ttfb:         {}ms\nelapsed:      {}ms",
            first.unwrap_or_default().as_millis(),
            before.elapsed().as_millis()
        );
        eprintln!(
            "prompt tok:   {} (cache hit {} / miss {}, ratio {})",
            usage.prompt_tokens,
            usage.prompt_cache_hit_tokens,
            usage.prompt_cache_miss_tokens,
            format_hit_ratio(&usage)
        );
        eprintln!("completion:   {} tok", usage.completion_tokens);
        eprintln!(
            "est. cost:    {} (saved ~{} input tok via cache)",
            pricing::format_cost(tracker.cumulative_cost()),
            tracker.saved_tokens()
        );
        if let Some(id) = session {
            eprintln!("session:      {id} (--resume to continue)")
        }
    }
    Ok(())
}
