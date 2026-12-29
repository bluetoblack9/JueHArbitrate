//! CLI-owned services for the inline terminal. No terminal I/O in callbacks.
use super::{
    subcommands, tui_distill::DistillCommand, tui_review, tui_session::SessionHost, vision,
};
use crate::upgrade::Upgrader;
use arbitrate_agent::{
    memory_hook::ObserveResult,
    session::{SessionBuilder, SessionRuntime},
};
use arbitrate_core::{config, i18n, paths::Paths};
use arbitrate_llm::opencatalog::{self, CatalogClient, Catalogue};
use arbitrate_state::{
    atomic::format_rfc3339_utc,
    checkpoint::{
        CheckpointConfig, CheckpointManager, CheckpointSink, RedoOptions, RestoreOptions,
        UndoOptions,
    },
    skillstats,
};
use arbitrate_tools::{
    askuser, cancel::CancelSignal, routines::store::Store as RoutineStore, worktree::Manager,
};
use arbitrate_tui::{
    clipimage::{self, GrabOptions},
    loop_driver::{
        ChannelApprovalAdapter, ChannelBatchAskAdapter, ChannelSingleAskAdapter, LoopChannels,
        TurnCancelSlot,
    },
    markdown::ThemeKind,
    model::{Mode, Startup},
    ports::{
        BoxFuture, CapturedOutput, Clipboard, CommandRequest as Request, CommandResult as Response,
        CronBadgeProvider, Host, IdleSync, Prediction, Prepared, SessionNotifier, SubcommandRunner,
        Submission, TuiOptions, WorktreePanelProvider, WorktreeRow,
    },
    render::Block,
    run::Runtime,
    statusbar::UsageSnapshot,
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;
pub(super) struct Channels {
    slot: TurnCancelSlot,
    events: LoopChannels,
    notices: mpsc::Sender<String>,
    observations: mpsc::Receiver<ObserveResult>,
}
impl Channels {
    pub fn install(
        builder: &mut SessionBuilder<'_>,
        cancel: CancelSignal,
        warnings: Arc<dyn CheckpointSink>,
    ) -> Self {
        let mut events = LoopChannels::minimal(cancel.clone());
        let slot = TurnCancelSlot::new(cancel);
        let (approval, rx) = mpsc::channel(4);
        events.approval_rx = Some(rx);
        let (single, rx) = mpsc::channel(4);
        events.single_ask_rx = Some(rx);
        let (batch, rx) = mpsc::channel(4);
        events.batch_ask_rx = Some(rx);
        let (notices, rx) = mpsc::channel(64);
        events.notice_rx = Some(rx);
        let (wake_tx, wake_rx) = mpsc::channel(1);
        events.m4_wake_rx = Some(wake_rx);
        builder.on_subagent_wake = Some(Arc::new(move || {
            let _ = wake_tx.try_send(arbitrate_tui::elm::M4WakeEvent {
                source: "subagent".into(),
                summary: String::new(),
            });
        }));
        let notice_tx = notices.clone();
        builder.on_subagent_diagnostic = Some(Arc::new(move |line| {
            if let Err(
                mpsc::error::TrySendError::Closed(line) | mpsc::error::TrySendError::Full(line),
            ) = notice_tx.try_send(line)
            {
                warnings.warn(&line);
            }
        }));
        let (observe, observations) = mpsc::channel(16);
        builder
            .policy
            .set_approval_callback(Some(Arc::new(ChannelApprovalAdapter::new(
                approval,
                slot.clone(),
            ))));
        builder.ask_user.set_mode(askuser::Mode::Ask);
        builder
            .ask_user
            .set_single_callback(Some(Arc::new(ChannelSingleAskAdapter::new(
                single,
                slot.clone(),
            ))));
        builder
            .ask_user
            .set_batch_callback(Some(Arc::new(ChannelBatchAskAdapter::new(
                batch,
                slot.clone(),
            ))));
        builder.memory.observe_results = Some(observe);
        Self {
            slot,
            events,
            notices,
            observations,
        }
    }
}
pub(super) struct Options {
    pub root: PathBuf,
    pub cwd: PathBuf,
    pub provider: String,
    pub catalog_key: Option<String>,
    pub catalog: Option<CatalogClient>,
    pub script: Option<Vec<String>>,
    pub no_save: bool,
    pub keep: bool,
    pub theme: String,
    pub resumed: bool,
    pub suggest: bool,
    pub warnings: Arc<dyn CheckpointSink>,
    pub cron_store: Option<Arc<RoutineStore>>,
    pub notifier: Option<super::headless::Notifier>,
    pub session_notify_seconds: i64,
}
struct Services {
    session: Arc<SessionHost>,
    paths: Paths,
    options: Options,
    upgrader: Arc<Upgrader>,
    config_lock: tokio::sync::Mutex<()>,
}
struct CronBadge {
    store: Arc<RoutineStore>,
    count: AtomicUsize,
}

impl CronBadgeProvider for CronBadge {
    fn badge_text(&self) -> Option<String> {
        let count = self.count.load(Ordering::Relaxed);
        (count > 0).then(|| format!("cron {count}"))
    }

    fn refresh(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            let store = self.store.clone();
            let count = match tokio::task::spawn_blocking(move || store.try_list()).await {
                Ok(Ok(Some(jobs))) => jobs.len(),
                Ok(Ok(None)) => return,
                Ok(Err(_)) | Err(_) => 0,
            };
            self.count.store(count, Ordering::Relaxed);
        })
    }
}

struct InteractiveNotifier(super::headless::Notifier);

impl SessionNotifier for InteractiveNotifier {
    fn notify_turn_complete(
        &self,
        _session_id: String,
        notification: arbitrate_agent::Notification,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => Ok(()),
                result = async { (self.0)(notification).await } => result,
            }
        })
    }
}

struct Worktrees(Arc<Manager>);

impl WorktreePanelProvider for Worktrees {
    fn active_count(&self) -> usize {
        self.0.list().len()
    }

    fn list(&self, cancel: CancelSignal) -> BoxFuture<'_, Result<Vec<WorktreeRow>, String>> {
        Box::pin(async move {
            self.0.list_from_disk(&cancel).await.map(|rows| {
                rows.into_iter()
                    .map(|row| WorktreeRow {
                        id: row.id,
                        branch: row.branch,
                        path: row.path,
                    })
                    .collect()
            })
        })
    }
}

struct Subagents {
    manager: Option<Arc<arbitrate_agent::subagent::Manager>>,
    templates: arbitrate_tools::spawner::Templates,
}

impl arbitrate_tui::ports::SubagentPanelProvider for Subagents {
    fn badge_counts(&self) -> (usize, usize) {
        self.manager
            .as_ref()
            .map_or((0, 0), |m| (m.active_count(), m.pending_done_count()))
    }

    fn latest_pending_notice(&self) -> Option<arbitrate_tui::ports::SubagentNoticePreview> {
        self.manager
            .as_ref()
            .and_then(|m| m.latest_pending_notice())
            .map(|nt| arbitrate_tui::ports::SubagentNoticePreview {
                sub_sid: nt.sub_sid,
                status: nt.status,
                description: nt.description,
            })
    }

    fn query_panel(
        &self,
        query: arbitrate_tui::ports::AgentsQuery,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<arbitrate_tui::ports::AgentsPanelView, String>> {
        Box::pin(async move {
            use arbitrate_core::agenttypes::Origin;
            use arbitrate_state::subagents::{ListFilter, Status};
            use arbitrate_tui::ports::{AgentTypeRow, AgentsPanelView, AgentsQuery, SubagentRow};

            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            if matches!(query, AgentsQuery::Types) {
                let set = self.templates.definitions();
                let rows = set
                    .list()
                    .into_iter()
                    .map(|def| AgentTypeRow {
                        name: def.name.clone(),
                        origin: def.origin.as_str().to_owned(),
                        provider: def.provider.clone(),
                        model: def.model.clone(),
                        effort: def.effort.clone(),
                        description: def.description.clone(),
                        shadowed: set
                            .shadowed(&def.name)
                            .iter()
                            .map(|o| o.as_str().to_owned())
                            .collect(),
                    })
                    .collect();
                return Ok(AgentsPanelView::Types { rows });
            }
            let Some(manager) = &self.manager else {
                return Ok(AgentsPanelView::Unavailable {
                    message: "/agents: unavailable (--no-save or session not initialised)".into(),
                });
            };
            let current_sid = manager.active_parent_id();
            let show_all = matches!(query, AgentsQuery::All) || current_sid.is_empty();
            let all = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err("cancelled".into()),
                result = manager.list_project(ListFilter::default()) => result?,
            };
            let project_total = all.subagents.len();
            let rows = all
                .subagents
                .into_iter()
                .filter(|s| show_all || s.parent_sid == current_sid)
                .map(|s| {
                    let status = match s.status {
                        Status::Active => "active",
                        Status::Completed => "completed",
                        Status::Failed => "failed",
                        Status::Killed => "killed",
                        Status::Orphaned => "orphaned",
                        Status::Promoted => "promoted",
                    }
                    .to_owned();
                    let total_tokens = s
                        .tokens
                        .map(|t| t.prompt.saturating_add(t.completion))
                        .unwrap_or(0);
                    SubagentRow {
                        sub_sid: s.sub_sid,
                        agent_type: s.agent_type,
                        background: s.background,
                        notified: s.notified,
                        status,
                        description: s.description,
                        total_tokens,
                    }
                })
                .collect();
            let custom_types_count = self
                .templates
                .definitions()
                .list()
                .into_iter()
                .filter(|d| d.origin != Origin::Builtin)
                .count();
            Ok(AgentsPanelView::Rows {
                show_all,
                current_sid,
                rows,
                project_total,
                custom_types_count,
            })
        })
    }
}
pub(super) async fn run(
    mut options: Options,
    session: SessionRuntime,
    channels: Channels,
) -> Result<(), String> {
    let paths = Paths::from_root(&options.root);
    let (keys, warnings) = arbitrate_tui::run::load_keys(&paths);
    if !warnings.is_empty() {
        eprint!("{warnings}")
    }
    let theme = match options.theme.to_ascii_lowercase().as_str() {
        "dark" => Some(ThemeKind::Dark),
        "light" => Some(ThemeKind::Light),
        _ => None,
    };
    let template = Startup {
        interactive: true,
        cwd: options.cwd.clone(),
        provider: (!options.provider.is_empty()).then(|| options.provider.clone()),
        version: env!("CARGO_PKG_VERSION").into(),
        theme,
        resumed: options.resumed,
        suggestions: options.suggest,
        keys: if let arbitrate_tui::msg::Msg::Keys(keys) = keys {
            Some(keys)
        } else {
            None
        },
        ..Default::default()
    };
    let cwd = options.cwd.clone();
    let root = options.root.clone();
    let sink = options.warnings.clone();
    let keep_on_exit = options.keep;
    let make = move |id: &str| {
        Some(Arc::new(CheckpointManager::new(CheckpointConfig {
            root: root.clone(),
            session_id: id.into(),
            project_abs: cwd.clone(),
            cwd: cwd.clone(),
            keep_on_exit,
            sink: Some(sink.clone()),
            git: None,
            clock: None,
        })))
    };
    let worktrees = session.worktrees.clone();
    let subagents = session.subagents.clone();
    let agent_templates = session.agent_templates.clone();
    let session = Arc::new(SessionHost::new(
        session,
        template,
        (!options.no_save).then(|| Arc::new(make) as super::tui_session::CheckpointFactory),
    ));
    let tx = channels.notices.clone();
    let upgrader = Arc::new(
        Upgrader::new(options.no_save).with_download_progress(move |line| {
            let _ = tx.try_send(line.into());
        }),
    );
    let script = options.script.take();
    let protected = GrabOptions::from_env(&paths, &options.cwd, options.no_save).protected_dirs;
    let mut ports = TuiOptions::new(session.clone());
    ports.no_save = options.no_save;
    ports.session_notify_seconds = options.session_notify_seconds;
    ports.m4_slots.cron = options.cron_store.take().map(|store| {
        Arc::new(CronBadge {
            store,
            count: AtomicUsize::new(0),
        }) as Arc<dyn CronBadgeProvider>
    });
    ports.m4_slots.notifier = options
        .notifier
        .take()
        .map(|notify| Arc::new(InteractiveNotifier(notify)) as Arc<dyn SessionNotifier>);
    ports.m4_slots.goal = Some(session.clone());
    ports.m4_slots.worktrees =
        worktrees.map(|manager| Arc::new(Worktrees(manager)) as Arc<dyn WorktreePanelProvider>);
    ports.m4_slots.subagents = Some(Arc::new(Subagents {
        manager: subagents,
        templates: agent_templates,
    }));
    ports.upgrade = Some(upgrader.clone());
    let host = Arc::new(Services {
        session: session.clone(),
        paths,
        options,
        upgrader,
        config_lock: Default::default(),
    });
    ports.subcommands = Some(host.clone());
    let mut rt = Runtime::new(ports, host, channels.slot);
    rt.keylog = std::env::var_os("SEEK_KEYLOG").map(PathBuf::from);
    rt.protected_dirs = protected;
    rt.observations = Some(channels.observations);
    let start = session.startup();
    let result = if let Some(script) = script {
        arbitrate_tui::test_driver::run_script(
            start,
            rt,
            channels.events,
            script,
            &mut std::io::stdout(),
            &mut std::io::stderr(),
        )
        .await
    } else {
        arbitrate_tui::run(start, rt, channels.events).await
    };
    for warning in session.shutdown().await {
        eprintln!("{warning}")
    }
    result.map_err(|e| e.to_string())
}
impl SubcommandRunner for Services {
    fn run_captured<'a>(
        &'a self,
        verb: &'a str,
        args: &'a [String],
    ) -> BoxFuture<'a, CapturedOutput> {
        Box::pin(async move {
            let (stdout, stderr, error) = subcommands::run_captured(verb, args).await;
            CapturedOutput {
                stdout,
                stderr,
                error,
            }
        })
    }
}
fn notice(value: impl Into<String>) -> Response {
    Response::Blocks(vec![Block::Notice(value.into())])
}
fn describe(e: impl std::fmt::Display) -> String {
    e.to_string()
}
impl Host for Services {
    fn sync_idle(&self) -> Option<IdleSync> {
        Some(self.session.sync_idle())
    }
    fn turn_version(&self) -> u64 {
        self.session.turn_version()
    }
    fn usage(&self) -> Option<UsageSnapshot> {
        Some(self.session.usage())
    }
    fn prediction(&self, cancel: CancelSignal) -> Option<Prediction> {
        self.session.prediction(cancel)
    }
    fn cycle_mode(&self, mode: Mode) -> Result<(), String> {
        self.session.cycle_mode(mode)
    }
    fn revoke_preapproval(&self) {
        self.session.revoke_preapproval()
    }
    fn upgrade_hint(&self, cancel: CancelSignal) -> BoxFuture<'_, Option<String>> {
        Box::pin(self.upgrader.probe_on_start(cancel))
    }
    fn clipboard(&self, cancel: CancelSignal) -> BoxFuture<'_, Result<Option<Clipboard>, String>> {
        Box::pin(async move {
            let opts = GrabOptions::from_env(&self.paths, &self.options.cwd, self.options.no_save);
            if let Ok(path) = clipimage::grab(&cancel, opts).await {
                return Ok(Some(Clipboard::Image(path)));
            }
            if cancel.is_cancelled() {
                return Ok(None);
            }
            clipimage::read_clipboard_text(&cancel)
                .await
                .map(|s| (!s.is_empty()).then_some(Clipboard::Text(s)))
                .map_err(describe)
        })
    }
    fn expand_images(
        &self,
        input: Submission,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<Prepared, String>> {
        Box::pin(async move {
            let model = self.session.with_runtime(|s| s.agent.model().to_string())?;
            let cwd = self.options.cwd.clone();
            let assets = (!self.options.no_save).then(|| self.paths.project_assets(&cwd));
            tokio::task::spawn_blocking(move || {
                vision::expand(&cwd, assets.as_deref(), &model, input, &cancel)
            })
            .await
            .map_err(describe)?
        })
    }
    fn expand_files(
        &self,
        mut p: Prepared,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<Prepared, String>> {
        Box::pin(async move {
            let router = self.session.with_runtime(|s| s.router.clone())?;
            (p.text, p.files) = match p.document_source.take() {
                Some(source) => router.route_into(&cancel, &source, p.text).await,
                None => router.route(&cancel, &p.text).await,
            };
            Ok(p)
        })
    }
    fn command(
        &self,
        request: Request,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<Response, String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            match request {
                Request::Session(verb) => {
                    let (start, warnings) = self.session.switch(verb, cancel).await?;
                    Ok(Response::Switch(Box::new(start), warnings))
                }
                Request::Review(req) => tui_review::Commands::new(&self.options.cwd, cancel)
                    .review(req)
                    .await
                    .map(Response::Review),
                Request::DistillMemory | Request::DistillSkills { .. } | Request::Save(_) => {
                    let task = self
                        .session
                        .with_runtime(|s| DistillCommand::capture(s, request))??;
                    task.run(cancel).await
                }
                Request::RefreshModels => self.refresh(cancel).await,
                Request::Checkpoint { verb, args } => {
                    let manager = self
                        .session
                        .with_runtime(SessionRuntime::checkpoint)?
                        .ok_or("checkpoints unavailable in this session")?;
                    let cwd = self.options.cwd.clone();
                    tokio::task::spawn_blocking(move || checkpoint(&manager, &cwd, verb, args))
                        .await
                        .map_err(describe)?
                }
                Request::SkillsUsed => {
                    if self.options.no_save {
                        return Err("/skills --used requires a saved session".into());
                    }
                    let id = self.session.with_runtime(|s| s.id.clone())?;
                    let path = self.paths.user_skill_stats();
                    tokio::task::spawn_blocking(move || {
                        let mut report = skillstats::read_stats(&path).map_err(describe)?;
                        report.entries.retain(|e| e.session_id == id);
                        let mut rows: Vec<_> =
                            skillstats::aggregate_calls(&report.entries, None, 0)
                                .into_iter()
                                .collect();
                        rows.sort_by(|(left, a), (right, b)| {
                            b.count.cmp(&a.count).then_with(|| left.cmp(right))
                        });
                        if rows.is_empty() {
                            return Ok(notice("No skills used in this session"));
                        }
                        Ok(notice(
                            rows.into_iter()
                                .map(|(name, a)| {
                                    format!(
                                        "{name} ×{} · {}",
                                        a.count,
                                        format_rfc3339_utc(a.last_used)
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n"),
                        ))
                    })
                    .await
                    .map_err(describe)?
                }
                Request::Diagnose { mode, theme } => {
                    let start = self.session.startup();
                    let (created, counts, model) = self
                        .session
                        .with_runtime(|s| (s.created_at(), s.counts(), s.agent.model().to_owned()))
                        .unwrap_or_else(|_| {
                            (
                                None,
                                start.counts.unwrap_or_default(),
                                start.status.model.clone(),
                            )
                        });
                    let path = self.paths.root().join(config::FILENAME);
                    let cfg = tokio::task::spawn_blocking(move || config::load_from(&path))
                        .await
                        .map_err(describe)?;
                    // Never echo malformed configuration bytes or parser diagnostics.
                    let config_summary = match cfg {
                        Ok(cfg) => {
                            let mut providers: Vec<_> = cfg.providers.keys().cloned().collect();
                            providers.sort();
                            format!(
                                "default: {} · configured: {}",
                                cfg.default_provider,
                                providers.join(", ")
                            )
                        }
                        Err(_) => "config unavailable".to_owned(),
                    };
                    let session = if let Some(created) = created {
                        let (turns, tools) = counts;
                        format!(
                            "{} · {turns} turns · {tools} tools · {}",
                            start.session_id,
                            format_rfc3339_utc(created)
                        )
                    } else if self.options.no_save {
                        "ephemeral".into()
                    } else {
                        let (turns, tools) = counts;
                        format!("{} · {turns} turns · {tools} tools", start.session_id)
                    };
                    let provider = start.provider.as_deref().unwrap_or("DeepSeek");
                    Ok(notice(format!(
                        "{} · {}/{}\nprovider: {provider} · model: {model} · mode: {mode:?} · theme: {theme:?}\n{config_summary}\nsession: {session}\ncwd: {}\nRedact sensitive paths before sharing.",
                        super::help::VERSION,
                        std::env::consts::OS,
                        std::env::consts::ARCH,
                        start.cwd.display()
                    )))
                }
                Request::Setup { .. } | Request::Language(_) => {
                    let _lock = self.config_lock.lock().await;
                    let path = self.paths.root().join(config::FILENAME);
                    let is_lang = matches!(request, Request::Language(_));
                    if let Request::Language(lang) = &request {
                        i18n::set_default(Some(i18n::Bundle::new(lang)))
                    }
                    tokio::task::spawn_blocking(move || {
                        let map_err = |e: arbitrate_core::config::ConfigError| {
                            if is_lang {
                                i18n::t("lang.persist_failed", &[i18n::Arg::Str(e.to_string())])
                            } else {
                                e.to_string()
                            }
                        };
                        let mut config = config::load_from(&path).map_err(map_err)?;
                        let message = match request {
                            Request::Setup { provider, key } => {
                                config::set_key(&mut config, &provider, &key.0);
                                if config.default_provider.is_empty() {
                                    config.default_provider = provider.clone()
                                }
                                format!("{provider} API key saved. Restart arbitrate to use it.")
                            }
                            Request::Language(lang) => {
                                config.language = lang.clone();
                                i18n::t("lang.switched", &[i18n::Arg::Str(lang)])
                            }
                            _ => unreachable!(),
                        };
                        config::save_to(&path, &config).map_err(map_err)?;
                        Ok(notice(message))
                    })
                    .await
                    .map_err(describe)?
                }
                Request::Upgrade(_)
                | Request::Buffered { .. }
                | Request::Worktrees
                | Request::Agents(_) => Err("invalid host request".into()),
            }
        })
    }
}
impl Services {
    async fn refresh(&self, cancel: CancelSignal) -> Result<Response, String> {
        let key = self
            .options
            .catalog_key
            .as_deref()
            .ok_or("model refresh requires OpenCode")?;
        if !opencatalog::enabled() {
            return Err("model refresh disabled".into());
        }
        let client = match self.options.catalog.clone() {
            Some(c) => c,
            None => opencatalog::default_client(true).map_err(describe)?,
        };
        let path = opencatalog::cache_path(&self.paths);
        let result=Catalogue::new().refresh_until(&client,key,(!self.options.no_save).then_some(path.as_path()),async{
            tokio::select!{_=cancel.cancelled()=>{},_=tokio::time::sleep(Duration::from_secs(20))=>{}}
        }).await.map_err(describe)?.ok_or("model refresh cancelled or timed out")?;
        Ok(notice(format!("refreshed {result} models")))
    }
}
fn resolve_checkpoint_path(cwd: &std::path::Path, raw: &str) -> Result<PathBuf, String> {
    let candidate = PathBuf::from(raw);
    let joined = if candidate.is_absolute() {
        candidate
    } else {
        cwd.join(candidate)
    };
    let abs = std::path::absolute(&joined).map_err(describe)?;
    if !raw.ends_with(['/', '\\'])
        && let (Some(parent), Some(name)) = (abs.parent(), abs.file_name())
        && let Ok(canonical_parent) = arbitrate_core::paths::canonical_project_root(parent)
    {
        return Ok(canonical_parent.join(name));
    }
    Ok(abs)
}

fn checkpoint(
    manager: &CheckpointManager,
    cwd: &std::path::Path,
    verb: &str,
    args: Vec<String>,
) -> Result<Response, String> {
    let mut force = false;
    let mut value = None;
    for arg in args {
        if arg == "--force" || arg == "-f" {
            force = true
        } else if arg.starts_with('-') || value.replace(arg).is_some() {
            return Err(format!("invalid arguments to {verb}"));
        }
    }
    match verb {
        "/checkpoints" => {
            if force || value.is_some() {
                return Err("invalid arguments to /checkpoints".into());
            }
            let list = manager.list_git_checkpoints().map_err(describe)?;
            if list.is_empty() {
                return Ok(notice("No checkpoints"));
            }
            Ok(notice(
                list.into_iter()
                    .map(|p| format!("turn {} · {} · {}", p.turn, p.commit_sha, p.label))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ))
        }
        "/restore" => {
            let turn = match value.as_deref() {
                None | Some("latest" | "last") => 0,
                Some(s) => s
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("expected last or a positive turn")?,
            };
            let r = manager
                .restore_git(RestoreOptions {
                    turn,
                    force,
                    dry_run: false,
                })
                .map_err(describe)?;
            Ok(notice(format!(
                "restored turn {} · {} files · HEAD unchanged",
                r.checkpoint.turn,
                r.affected_files.len()
            )))
        }
        "/undo" | "/redo" => {
            let path = value
                .as_deref()
                .map(|raw| resolve_checkpoint_path(cwd, raw))
                .transpose()?;
            let (mut blocks, error) = if verb == "/undo" {
                let result = manager.undo(UndoOptions {
                    path,
                    count: 1,
                    force,
                });
                (
                    result
                        .completed
                        .into_iter()
                        .map(|r| Block::Notice(format!("undone: {}", r.restored)))
                        .collect::<Vec<_>>(),
                    result.error,
                )
            } else {
                let result = manager.redo(RedoOptions {
                    path,
                    count: 1,
                    force,
                });
                (
                    result
                        .completed
                        .into_iter()
                        .map(|r| Block::Notice(format!("redone: {}", r.restored)))
                        .collect(),
                    result.error,
                )
            };
            if let Some(e) = error {
                blocks.push(Block::Error(e.to_string()))
            }
            if blocks.is_empty() {
                return Ok(notice("no changes"));
            }
            Ok(Response::Blocks(blocks))
        }
        _ => Err("unknown checkpoint command".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrate_agent::{
        AgentConfig, Lane,
        hooks::{PrePromptHook, PrePromptIn},
        session::{SessionBuilder, Storage},
        subagent::Notifier,
    };
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_llm::{ChatRequest, Provider, ProviderFuture};
    use arbitrate_state::{
        session::{Session, Store},
        subagents::{Event, SubagentStore, Tokens},
    };
    use arbitrate_tools::{cancel::CancelSource, permission::Preference};
    use arbitrate_tui::ports::{AgentsQuery, SubagentPanelProvider};
    use std::fs::OpenOptions;
    use tokio::sync::watch;

    #[tokio::test]
    async fn cron_badge_tracks_external_changes_and_keeps_snapshot_during_lock_contention() {
        use arbitrate_tools::routines::{
            flock::FileLock,
            job::{Job, Status},
            store::CreateOptions,
        };

        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::from_root(tmp.path().to_owned());
        let store = Arc::new(RoutineStore::new(paths.cron_jobs()));
        let badge = CronBadge {
            store: store.clone(),
            count: AtomicUsize::new(0),
        };
        badge.refresh().await;
        assert_eq!(badge.badge_text(), None);
        assert!(!paths.cron_dir().exists());

        let job = Job::from_v1_json_line(
            r#"{"schema_version":1,"name":"one-shot","schedule":"@every 1m","prompt":"fixture","max_runs":1,"last_status":"scheduled"}"#,
        )
        .unwrap();
        store.create(job, CreateOptions::default()).unwrap();
        // A valid atomic snapshot can predate the lock file.
        let lock_path = paths.cron_dir().join("jobs.jsonl.lock");
        std::fs::remove_file(&lock_path).unwrap();
        badge.refresh().await;
        assert_eq!(badge.badge_text().as_deref(), Some("cron 1"));
        assert!(!lock_path.exists());

        let good = std::fs::read(store.path()).unwrap();
        {
            let lock = FileLock::try_lock(&lock_path).unwrap().unwrap();
            std::fs::write(store.path(), b"corrupt\n").unwrap();
            tokio::time::timeout(Duration::from_secs(3), badge.refresh())
                .await
                .expect("badge refresh must not wait for the file lock");
            assert_eq!(badge.badge_text().as_deref(), Some("cron 1"));
            drop(lock);
        }
        badge.refresh().await;
        assert_eq!(badge.badge_text(), None);
        std::fs::write(store.path(), good).unwrap();
        badge.refresh().await;
        assert_eq!(badge.badge_text().as_deref(), Some("cron 1"));
        store
            .mark_run("one-shot", "fixture-run", Status::Completed, "", 200)
            .unwrap();
        badge.refresh().await;
        assert_eq!(badge.badge_text(), None);
    }

    struct IdleProvider;
    impl Provider for IdleProvider {
        fn name(&self) -> &str {
            "idle"
        }
        fn chat_stream<'a>(
            &'a self,
            _: &'a ChatRequest,
            _: watch::Receiver<bool>,
        ) -> ProviderFuture<'a> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test]
    async fn installed_channels_coalesce_manager_backfill_and_wake_on_delivery() {
        struct Warnings;
        impl CheckpointSink for Warnings {
            fn warn(&self, message: &str) {
                panic!("unexpected warning: {message}");
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let cwd = canonical_project_root(dir.path()).unwrap();
        let paths = Paths::from_root(cwd.join("home"));
        let store = Store::at(paths.sessions()).unwrap();
        let session = Session::new("model", "", "", false, false).unwrap();
        let (_source, signal) = CancelSource::new();
        let cfg = AgentConfig::new(Lane::Provider(Arc::new(IdleProvider)), "model");
        let mut builder = SessionBuilder::new(&paths, &cwd, cfg, Preference::Deny, "date").unwrap();
        let mut channels = Channels::install(&mut builder, signal.clone(), Arc::new(Warnings));
        let rt = builder
            .start(Storage::Create { store, session }, &signal)
            .await
            .unwrap();

        let manager = rt.subagents.clone().unwrap();
        let wakes = channels.events.m4_wake_rx.as_mut().unwrap();
        let sub_store = SubagentStore::new(&paths, &cwd);
        for (description, ended_at) in [("first", 1_700_000_005), ("latest", 1_700_000_006)] {
            let sid = sub_store.allocate(&rt.id, 1_700_000_000).unwrap();
            sub_store
                .append_event(
                    &Event::started(
                        sid.clone(),
                        1_700_000_000,
                        rt.id.clone(),
                        1,
                        "explore".into(),
                        description.into(),
                        None,
                    )
                    .with_background(true),
                )
                .unwrap();
            sub_store
                .append_event(&Event::completed(sid, ended_at, Tokens::default()))
                .unwrap();
            assert_eq!(manager.recover_notices().await.unwrap(), 1);
        }

        let wake = wakes
            .try_recv()
            .expect("manager backfill must wake the TUI");
        assert_eq!(wake.source, "subagent");
        assert!(wake.summary.is_empty());
        assert!(matches!(
            wakes.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(
            manager.latest_pending_notice().unwrap().description,
            "latest"
        );
        assert_eq!(manager.pending_done_count(), 2);

        let pre = Notifier::new(manager.clone())
            .on_pre_prompt(
                PrePromptIn {
                    user_text: "hi",
                    history: &[],
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(pre.prepend.len(), 2);
        pre.on_commit.unwrap()();
        let wake = wakes.try_recv().expect("notice delivery must wake the TUI");
        assert_eq!(wake.source, "subagent");
        assert!(wake.summary.is_empty());
        assert_eq!(manager.pending_done_count(), 0);
        assert!(rt.shutdown().await.is_empty());
    }

    #[tokio::test]
    async fn subagents_query_panel_cancels_while_notified_flush_blocks_on_index_lock() {
        let dir =
            std::env::temp_dir().join(format!("arbitrate-tui-host-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cwd = dir.join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        let cwd = canonical_project_root(&cwd).unwrap();
        let paths = Paths::from_root(dir.join("home"));

        let store = Store::at(paths.sessions()).unwrap();
        let session = Session::new("model", "", "", false, false).unwrap();
        let (_src, start_cancel) = CancelSource::new();
        let cfg = AgentConfig::new(Lane::Provider(Arc::new(IdleProvider)), "model");
        let rt = SessionBuilder::new(&paths, &cwd, cfg, Preference::Deny, "date")
            .unwrap()
            .start(Storage::Create { store, session }, &start_cancel)
            .await
            .unwrap();

        // Seed one completed background subagent row for this session and recover it into inbox.
        let sub_store = SubagentStore::new(&paths, &cwd);
        let sub_sid = sub_store.allocate(&rt.id, 1_700_000_000).unwrap();
        sub_store
            .append_event(
                &Event::started(
                    sub_sid.clone(),
                    1_700_000_000,
                    rt.id.clone(),
                    1,
                    "explore".into(),
                    "blocked-flush".into(),
                    None,
                )
                .with_background(true),
            )
            .unwrap();
        sub_store
            .append_event(&Event::completed(sub_sid, 1_700_000_005, Tokens::default()))
            .unwrap();
        let manager = rt.subagents.clone().unwrap();
        assert_eq!(manager.recover_notices().await.unwrap(), 1);

        // Hold `subagents.jsonl.lock` exclusively before committing delivery so
        // `Event::notified` write blocks and `manager.list_project` waits in `flush_notified()`.
        let lock_path = paths
            .subagents_index(&cwd)
            .with_file_name("subagents.jsonl.lock");
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        lock_file.lock().unwrap();

        let notifier = Notifier::new(manager.clone());
        let pre = notifier
            .on_pre_prompt(
                PrePromptIn {
                    user_text: "hi",
                    history: &[],
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(pre.prepend.len(), 1);
        pre.on_commit.unwrap()();

        let provider = Subagents {
            manager: Some(manager),
            templates: rt.agent_templates.clone(),
        };

        let (q_src, q_sig) = CancelSource::new();
        let query_fut = provider.query_panel(AgentsQuery::Session, q_sig);
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            q_src.cancel();
        });
        let result = tokio::time::timeout(Duration::from_secs(2), query_fut)
            .await
            .expect("query_panel must cancel immediately while flush_notified is blocked");
        handle.await.unwrap();
        assert_eq!(result.unwrap_err(), "cancelled");

        let _ = lock_file.unlock();
        drop(lock_file);
        assert!(rt.shutdown().await.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
