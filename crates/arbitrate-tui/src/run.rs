//! Inline runtime. The model never owns a session lock, reader, or asynchronous task.
use crate::{
    elm::{AppModel, CoreMsg},
    keylog::KeyLog,
    loop_driver::{
        self, ActiveTurn, BlockingInputSource, CrosstermInputSource, InputPoll, InputReaderHandle,
        LoopChannels, TerminalInput, TurnCancelSlot,
    },
    markdown::ThemeKind,
    model::{Model, Startup},
    msg::{Effect, Msg},
    ports::{
        AgentsPanelView, AgentsQuery, CommandResult, Host, SubagentPanelProvider, TuiOptions,
        WorktreePanelProvider,
    },
    render::Block,
    terminal::InlineTerminal,
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use ratatui::backend::Backend;
use std::{
    collections::VecDeque,
    io::{self, IsTerminal, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::oneshot,
    task::JoinSet,
    time::{Interval, MissedTickBehavior},
};

pub struct Runtime {
    /// Optional acknowledgement for a paced input source (one submission at a time).
    pub(crate) input_ack: Option<std::sync::mpsc::Sender<()>>,
    pub observations:
        Option<tokio::sync::mpsc::Receiver<arbitrate_agent::memory_hook::ObserveResult>>,
    pub options: TuiOptions,
    pub host: Arc<dyn Host>,
    pub slot: TurnCancelSlot,
    pub clock: Box<dyn Fn() -> (Duration, i64) + Send + Sync>,
    pub protected_dirs: Vec<PathBuf>,
    pub keylog: Option<PathBuf>,
}
impl Runtime {
    pub fn new(options: TuiOptions, host: Arc<dyn Host>, slot: TurnCancelSlot) -> Self {
        let epoch = Instant::now();
        Self {
            observations: None,
            input_ack: None,
            options,
            host,
            slot,
            clock: Box::new(move || {
                (
                    epoch.elapsed(),
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs() as i64,
                )
            }),
            protected_dirs: vec![],
            keylog: None,
        }
    }
}

async fn worktree_panel(
    provider: Option<&dyn WorktreePanelProvider>,
    parent: CancelSignal,
) -> Vec<Block> {
    let Some(provider) = provider else {
        return vec![Block::Notice(
            "/worktrees: unavailable (worktree manager not wired)".into(),
        )];
    };
    let (cancel, signal) = parent.child();
    let list = provider.list(signal);
    tokio::pin!(list);
    let result = tokio::select! {
        biased;
        () = parent.cancelled() => {
            cancel.cancel();
            let _ = list.await;
            return vec![];
        }
        () = tokio::time::sleep(Duration::from_secs(5)) => {
            cancel.cancel();
            let _ = list.await;
            Err("timed out".into())
        }
        result = &mut list => result,
    };
    let mut rows = match result {
        Ok(rows) if rows.is_empty() => {
            return vec![Block::Notice(
                "no arbitrate-managed worktrees — created by the agent tool with isolation=\"worktree\" or direct enter_worktree calls".into()
            )];
        }
        Ok(rows) => rows,
        Err(error) => return vec![Block::Error(format!("/worktrees: {error}"))],
    };
    rows.sort_by(|a, b| b.id.cmp(&a.id));
    let mut lines = vec![format!("{:<22} {:<30} PATH", "WT-ID", "BRANCH")];
    lines.extend(rows.into_iter().map(|row| {
        format!(
            "{:<22} {:<30} {}",
            truncate_column(&row.id, 22),
            truncate_column(&row.branch, 30),
            row.path.display(),
        )
    }));
    vec![
        Block::Output(lines.join("\n")),
        Block::Notice("tip: git -C <path> status for per-tree change counts; arbitrate worktree gc to prune rescue stashes".into()),
    ]
}

fn truncate_column(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.into();
    }
    if width <= 1 {
        return text.chars().take(width).collect();
    }
    text.chars().take(width - 1).chain(['…']).collect()
}

fn collapse_one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

pub(crate) fn truncate_one_line(text: &str, max_scalars: usize) -> String {
    let flat = collapse_one_line(text);
    if flat.chars().count() <= max_scalars {
        return flat;
    }
    flat.chars().take(max_scalars).chain(['…']).collect()
}

fn short_sub_sid(sub_sid: &str) -> &str {
    match sub_sid.rsplit_once('-') {
        Some((_, tail)) if !tail.is_empty() => tail,
        _ => sub_sid,
    }
}

async fn agents_panel(
    provider: Option<&dyn SubagentPanelProvider>,
    query: AgentsQuery,
    parent: CancelSignal,
) -> Vec<Block> {
    let Some(provider) = provider else {
        let msg = match query {
            AgentsQuery::Types => {
                "/agents types: unavailable (--no-save or session not initialised)"
            }
            AgentsQuery::Session | AgentsQuery::All => {
                "/agents: unavailable (--no-save or session not initialised)"
            }
        };
        return vec![Block::Notice(msg.into())];
    };
    let (cancel, signal) = parent.child();
    let fut = provider.query_panel(query, signal);
    tokio::pin!(fut);
    let result = tokio::select! {
        biased;
        () = parent.cancelled() => {
            cancel.cancel();
            let _ = fut.await;
            return vec![];
        }
        () = tokio::time::sleep(Duration::from_secs(5)) => {
            cancel.cancel();
            let _ = fut.await;
            Err("timed out".into())
        }
        result = &mut fut => result,
    };
    let view = match result {
        Ok(view) => view,
        Err(error) => return vec![Block::Error(format!("/agents: {error}"))],
    };
    match view {
        AgentsPanelView::Unavailable { message } => vec![Block::Notice(message)],
        AgentsPanelView::Rows {
            show_all,
            current_sid,
            rows,
            project_total,
            custom_types_count,
        } => {
            let mut blocks = Vec::new();
            let project_wide = show_all || current_sid.is_empty();
            if rows.is_empty() {
                if !project_wide && project_total > 0 {
                    blocks.push(Block::Notice(format!(
                        "no subagents in this session yet — pass `--all` to see {project_total} from prior sessions in this project"
                    )));
                } else {
                    blocks.push(Block::Notice(
                        "no subagents in this project yet — the model spawns them via the `agent` tool".into(),
                    ));
                }
            } else {
                let banner = if project_wide {
                    format!("scope: all project sessions ({} subagents)", rows.len())
                } else {
                    format!(
                        "scope: current session {} ({} subagents) — pass `--all` for project-wide",
                        short_sub_sid(&current_sid),
                        rows.len()
                    )
                };
                blocks.push(Block::Notice(banner));
                let mut lines = vec![format!(
                    "{:<8} {:<11} {:<4} {:<10} {:<50} {:>8}",
                    "SUB-SID", "TYPE", "MODE", "STATUS", "DESCRIPTION", "TOKENS"
                )];
                lines.extend(rows.into_iter().map(|row| {
                    let mode = if row.background && row.notified {
                        "bg✓"
                    } else if row.background {
                        "bg"
                    } else {
                        "-"
                    };
                    let desc = collapse_one_line(&row.description);
                    format!(
                        "{:<8} {:<11} {:<4} {:<10} {:<50} {:>8}",
                        truncate_column(short_sub_sid(&row.sub_sid), 8),
                        truncate_column(&row.agent_type, 11),
                        mode,
                        truncate_column(&row.status, 10),
                        truncate_column(&desc, 50),
                        row.total_tokens
                    )
                }));
                blocks.push(Block::Output(lines.join("\n")));
            }
            if custom_types_count > 0 {
                blocks.push(Block::Notice(format!(
                    "{custom_types_count} custom agent type(s) defined — /agents types to list them"
                )));
            }
            blocks
        }
        AgentsPanelView::Types { rows } => {
            let mut blocks = vec![Block::Notice(format!(
                "{} agent type(s) defined (project > user > config > builtin on name collision)",
                rows.len()
            ))];
            let mut lines = vec![format!(
                "{:<18} {:<8} {:<22} DESCRIPTION",
                "TYPE", "ORIGIN", "LANE"
            )];
            let mut overrides = Vec::new();
            for row in rows {
                let mut lane = match (!row.provider.is_empty(), !row.model.is_empty()) {
                    (true, true) => format!("{}/{}", row.provider, row.model),
                    (true, false) => row.provider,
                    (false, true) => row.model,
                    (false, false) => "inherit".into(),
                };
                if !row.effort.is_empty() {
                    lane.push_str(&format!(" effort={}", row.effort));
                }
                let desc = collapse_one_line(&row.description);
                lines.push(format!(
                    "{:<18} {:<8} {:<22} {}",
                    truncate_column(&row.name, 18),
                    truncate_column(&row.origin, 8),
                    truncate_column(&lane, 22),
                    truncate_column(&desc, 60),
                ));
                if !row.shadowed.is_empty() {
                    overrides.push(format!(
                        "{} overrides: {}",
                        row.name,
                        row.shadowed.join(", ")
                    ));
                }
            }
            blocks.push(Block::Output(lines.join("\n")));
            for line in overrides {
                blocks.push(Block::Notice(line));
            }
            blocks
        }
    }
}

type Probe = Box<dyn FnOnce() -> (ThemeKind, Vec<TerminalInput>) + Send>;
struct Reader<S> {
    source: S,
    probe: Option<Probe>,
    ready: Option<oneshot::Sender<ThemeKind>>,
    resume: std::sync::mpsc::Receiver<()>,
    buffered: VecDeque<TerminalInput>,
}
impl<S: BlockingInputSource> BlockingInputSource for Reader<S> {
    fn poll_next(&mut self, timeout: Duration) -> InputPoll {
        if let Some(probe) = self.probe.take() {
            let (theme, keys) = probe();
            self.buffered = keys.into();
            if self.ready.take().unwrap().send(theme).is_err() || self.resume.recv().is_err() {
                return InputPoll::Closed;
            }
        }
        self.buffered
            .pop_front()
            .map_or_else(|| self.source.poll_next(timeout), InputPoll::Ready)
    }
}

/// Start the single reader before replay and keep it paused until raw-mode setup finishes.
#[allow(clippy::too_many_arguments)]
pub async fn run_with<B: Backend, S: BlockingInputSource>(
    mut start: Startup,
    runtime: Runtime,
    mut channels: LoopChannels,
    source: S,
    probe: impl FnOnce() -> (ThemeKind, Vec<TerminalInput>) + Send + 'static,
    width: impl FnOnce() -> u16,
    enter: impl FnOnce() -> io::Result<InlineTerminal<B>>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<()> {
    if channels.input_reader.is_some() || channels.terminal_rx.is_some() {
        return Err(io::Error::other("terminal reader already attached"));
    }
    let (ready, theme) = oneshot::channel();
    let (resume, wait) = std::sync::mpsc::channel();
    let (rx, handle) = InputReaderHandle::spawn(
        Reader {
            source,
            probe: Some(Box::new(probe)),
            ready: Some(ready),
            resume: wait,
            buffered: Default::default(),
        },
        Duration::from_millis(25),
    );
    channels.input_reader = Some(handle);
    channels.terminal_rx = Some(rx);
    let init = async {
        let theme = tokio::select! {
            biased;
            _ = channels.external_cancel.cancelled() => return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled")),
            t = theme => t.map_err(|_| io::Error::other("input reader stopped"))?,
        };
        start.theme = Some(theme);
        crate::replay::write_replay(&start.history, width(), theme, out)?;
        let terminal = enter()?;
        resume.send(()).map_err(|_| io::Error::other("input reader stopped"))?;
        Ok(terminal)
    }.await;
    drop(resume);
    let mut terminal = match init {
        Ok(t) => t,
        Err(e) => {
            loop_driver::shutdown(&mut channels, &mut None, None, |_| {}).await;
            return Err(e);
        }
    };
    let no_save = runtime.options.no_save;
    let mut model = Model::new(start);
    let result = drive(&mut terminal, &mut model, runtime, channels, out).await;
    drop(terminal);
    result?;
    if !no_save && !model.start.session_id.is_empty() {
        let id = crate::render::sanitize(&model.start.session_id).replace('\n', " ");
        writeln!(err, "session: {id}  (arbitrate --resume {id})")?;
    }
    for line in model.stream.stats.exit_summary(model.start.usage) {
        writeln!(err, "{line}")?
    }
    err.flush()
}

pub async fn run(
    mut start: Startup,
    mut runtime: Runtime,
    channels: LoopChannels,
) -> io::Result<()> {
    let cli = start.theme.map(|theme| match theme {
        ThemeKind::Light => "light",
        ThemeKind::Dark => "dark",
    });
    let env = |name| std::env::var(name).unwrap_or_default();
    let style = env("SEEK_STYLE");
    start.legacy = crate::paste::legacy_enabled(
        cfg!(windows),
        &env("WT_SESSION"),
        &env("TERM_PROGRAM"),
        &env("ConEmuPID"),
        &env("SEEK_LEGACY_CONHOST_INPUT"),
    );
    runtime.keylog = std::env::var_os("SEEK_KEYLOG").map(PathBuf::from);
    if start.version.is_empty() {
        start.version = env!("CARGO_PKG_VERSION").into()
    }
    if start.author.is_empty() {
        start.author = env!("CARGO_PKG_AUTHORS").into()
    }
    run_with(
        start,
        runtime,
        channels,
        CrosstermInputSource,
        move || crate::probe::startup_theme(cli, Some(&style)),
        || {
            if io::stdout().is_terminal() {
                crossterm::terminal::size().map_or(80, |s| s.0)
            } else {
                80
            }
        },
        || InlineTerminal::enter_stdout(1),
        &mut io::stdout(),
        &mut io::stderr(),
    )
    .await
}

#[derive(Default)]
struct Jobs {
    commands: std::collections::BTreeMap<u64, CancelSource>,
    tasks: JoinSet<Msg>,
    active: Option<ActiveTurn>,
    prepare: Option<CancelSource>,
    capture: Option<CancelSource>,
    prediction: Option<CancelSource>,
    goal_judge: Option<CancelSource>,
    notifications: Option<(CancelSource, CancelSignal)>,
    scan: Option<Arc<AtomicBool>>,
    pending: VecDeque<Block>,
}
fn cancel(slot: &mut Option<CancelSource>) {
    if let Some(source) = slot.take() {
        source.cancel()
    }
}
impl Jobs {
    fn stop_scan(&mut self) {
        if let Some(stop) = self.scan.take() {
            stop.store(true, Ordering::Release)
        }
    }
    fn stop(&mut self) {
        self.cancel_commands();
        self.stop_scan();
        cancel(&mut self.capture);
        cancel(&mut self.prepare);
        cancel(&mut self.prediction);
        cancel(&mut self.goal_judge);
        if let Some((source, _)) = self.notifications.take() {
            source.cancel();
        }
    }
    fn cancel_commands(&mut self) {
        for (_, source) in std::mem::take(&mut self.commands) {
            source.cancel();
        }
    }
    fn flush<B: Backend>(
        &mut self,
        t: &mut InlineTerminal<B>,
        theme: ThemeKind,
    ) -> Result<(), B::Error> {
        while let Some(block) = self.pending.front() {
            let size = t.terminal_size()?;
            if size.width == 0 || size.height == 0 {
                break;
            }
            let lines = block.lines(size.width, theme);
            if !t.try_commit(size.width, &lines)? {
                break;
            }
            self.pending.pop_front();
        }
        Ok(())
    }
    fn execute<B: Backend>(
        &mut self,
        fx: Effect,
        rt: &Runtime,
        cancel_signal: &CancelSignal,
        log: Option<&KeyLog>,
        terminal: &mut InlineTerminal<B>,
        out: &mut impl Write,
    ) -> io::Result<Option<Msg>> {
        let host = &rt.host;
        match fx {
            Effect::Reply(reply) => reply.send(),
            Effect::Set(setting) => {
                use crate::msg::Setting;
                let result = match &setting {
                    Setting::Model(id) => rt.options.agent.set_model(id),
                    Setting::Effort(value) => rt.options.agent.set_effort(value),
                };
                return Ok(Some(Msg::SettingChanged(setting, result)));
            }
            Effect::CancelCommand(id) => {
                if let Some(source) = self.commands.remove(&id) {
                    source.cancel();
                }
            }
            Effect::Command(id, request) => {
                let (source, signal) = cancel_signal.child();
                self.commands.insert(id, source);
                let host = host.clone();
                let runner = rt.options.subcommands.clone();
                let upgrade = rt.options.upgrade.clone();
                let worktrees = rt.options.m4_slots.worktrees.clone();
                let subagents = rt.options.m4_slots.subagents.clone();
                self.tasks.spawn(async move {
                    use crate::ports::CommandRequest;
                    let result = match request {
                        CommandRequest::Buffered { verb, args } => match runner {
                            None => Err("subcommand runner unavailable".into()),
                            Some(runner) => {
                                let out = runner.run_captured(&verb, &args).await;
                                Ok(CommandResult::Blocks(out.into_blocks()))
                            }
                        },
                        CommandRequest::Upgrade(opts) => match upgrade {
                            None => Err("upgrade unavailable".into()),
                            Some(service) => service
                                .run(opts, signal)
                                .await
                                .map(|out| {
                                    use crate::ports::UpgradeOutcome::*;
                                    let text = match out {
                                        AlreadyLatest { current } => {
                                            format!("already up to date ({current})")
                                        }
                                        DryRunVerified { from, to } => {
                                            format!("verified {from} → {to} (dry run)")
                                        }
                                        Upgraded { from, to } => {
                                            format!("upgraded {from} → {to}, restart arbitrate")
                                        }
                                    };
                                    CommandResult::Blocks(vec![Block::Notice(text)])
                                })
                                .map_err(|e| e.to_string()),
                        },
                        CommandRequest::Worktrees => Ok(CommandResult::Blocks(
                            worktree_panel(worktrees.as_deref(), signal).await,
                        )),
                        CommandRequest::Agents(query) => Ok(CommandResult::Blocks(
                            agents_panel(subagents.as_deref(), query, signal).await,
                        )),
                        other => host.command(other, signal).await,
                    };
                    Msg::CommandDone(id, result)
                });
            }
            Effect::Quit => unreachable!(),
            Effect::Commit(b) => self.pending.push_back(b),
            Effect::Clear => terminal.clear_visible().map_err(backend_error)?,
            Effect::Bell => {
                out.write_all(&[7])?;
                out.flush()?
            }
            Effect::Log(k) => {
                if let Some(log) = log {
                    log.record(k)
                }
            }
            Effect::Cancel => {
                cancel(&mut self.prepare);
                if let Some(active) = &self.active {
                    active.cancel.cancel();
                    rt.options.agent.cancel();
                }
            }
            Effect::Revoke => host.revoke_preapproval(),
            Effect::ChangeMode(mode) => {
                return Ok(Some(Msg::ModeChanged(mode, host.cycle_mode(mode))));
            }
            Effect::Intent(i) => return Ok(host.intent(i)),
            Effect::Scan(id, path) => {
                self.stop_scan();
                if !path.as_os_str().is_empty() {
                    let stop = Arc::new(AtomicBool::new(false));
                    self.scan = Some(stop.clone());
                    self.tasks.spawn_blocking(move || {
                        Msg::Scanned(id, crate::filepicker::scan(&path, &stop))
                    });
                }
            }
            Effect::Prepare(id, input) => {
                let (source, signal) = cancel_signal.child();
                self.prepare = Some(source);
                rt.slot.set(signal.clone());
                let host = host.clone();
                self.tasks.spawn(async move {
                    let result = async {
                        let input = host.expand_images(input, signal.clone()).await?;
                        if signal.is_cancelled() {
                            return Err("cancelled".into());
                        }
                        host.expand_files(input, signal).await
                    }
                    .await;
                    Msg::Prepared(id, result)
                });
            }
            Effect::Dispatch(id, p) => {
                let Some(source) = self.prepare.take() else {
                    return Ok(Some(Msg::Started(id, Err("cancelled".into()))));
                };
                let signal = rt.slot.current();
                let result = if signal.is_cancelled() {
                    Err("cancelled".into())
                } else if p.images.is_empty() && p.files.is_empty() {
                    rt.options.agent.prompt(&p.text, signal)
                } else {
                    rt.options
                        .agent
                        .prompt_files(&p.text, p.images, p.files, signal)
                };
                return Ok(Some(Msg::Started(
                    id,
                    result.map(|events| {
                        self.active = Some(ActiveTurn {
                            events,
                            cancel: source,
                        });
                        p.text
                    }),
                )));
            }
            Effect::CancelCapture => cancel(&mut self.capture),
            Effect::Capture(id) => {
                let (source, signal) = cancel_signal.child();
                self.capture = Some(source);
                let host = host.clone();
                self.tasks.spawn(async move {
                    Msg::Captured(id, host.clipboard(signal).await.ok().flatten())
                });
            }
            Effect::Predict(id) => {
                let (source, signal) = cancel_signal.child();
                self.prediction = Some(source);
                let host = host.clone();
                self.tasks.spawn(async move {
                    let Some(p) = host.prediction(signal.clone()) else {
                        return Msg::Predicted(id, None);
                    };
                    let value = tokio::select! {
                        _ = signal.cancelled() => None,
                        text = p.result => Some((p.token, text)),
                    };
                    Msg::Predicted(id, value)
                });
            }
            Effect::CancelPrediction => cancel(&mut self.prediction),
            Effect::Record(id, token, text) => {
                let agent = rt.options.agent.clone();
                let signal = self
                    .prediction
                    .as_ref()
                    .expect("prediction must be active")
                    .signal();
                self.tasks.spawn(async move {
                    Msg::Recorded(
                        id,
                        agent
                            .record_prediction(token, text, signal)
                            .await
                            .unwrap_or(false),
                    )
                });
            }
            Effect::GoalActive(active) => {
                if let Some(provider) = &rt.options.m4_slots.goal {
                    provider.set_active(active);
                }
            }
            Effect::GoalWrite(token, condition) => {
                let provider = rt.options.m4_slots.goal.clone();
                self.tasks.spawn(async move {
                    let result = match provider {
                        Some(provider) => {
                            provider.set_goal(token.session_id.clone(), condition).await
                        }
                        None => Err("session goal storage unavailable".into()),
                    };
                    Msg::GoalWritten(token, result)
                });
            }
            Effect::GoalJudge(token, condition, work) => {
                cancel(&mut self.goal_judge);
                let (source, signal) = cancel_signal.child();
                self.goal_judge = Some(source);
                let provider = rt.options.m4_slots.goal.clone();
                self.tasks.spawn(async move {
                    let verdict = match provider {
                        Some(provider) => provider.judge(condition, work, signal).await,
                        None => Err("judge unavailable".into()),
                    };
                    Msg::GoalJudged(token, verdict)
                });
            }
            Effect::NotifySession(session_id, notice) => {
                if let Some(notifier) = rt.options.m4_slots.notifier.clone()
                    && let Some(cancel) = self
                        .notifications
                        .as_ref()
                        .map(|(_, signal)| signal.clone())
                    && !cancel.is_cancelled()
                {
                    self.tasks.spawn(async move {
                        let _ = notifier
                            .notify_turn_complete(session_id, notice, cancel)
                            .await;
                        Msg::SessionNotified
                    });
                }
            }
            Effect::CancelGoalJudge => cancel(&mut self.goal_judge),
            Effect::GoalSubmit(token, directive) => {
                return Ok(Some(Msg::GoalSubmit(token, directive)));
            }
        }
        Ok(None)
    }
}

fn backend_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}
fn interval(period: Duration) -> Interval {
    let mut iv = tokio::time::interval(period.max(Duration::from_millis(1)));
    iv.set_missed_tick_behavior(MissedTickBehavior::Skip);
    iv
}

pub async fn drive<B: Backend>(
    terminal: &mut InlineTerminal<B>,
    model: &mut Model,
    mut rt: Runtime,
    mut channels: LoopChannels,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut jobs = Jobs {
        notifications: Some(channels.external_cancel.child()),
        ..Jobs::default()
    };
    model.set_session_notify_seconds(
        rt.options
            .m4_slots
            .notifier
            .as_ref()
            .map(|_| rt.options.session_notify_seconds),
    );
    let cron = rt
        .options
        .m4_slots
        .cron
        .clone()
        .filter(|_| !rt.options.no_save);
    let mut cron_refresh = interval(Duration::from_secs(1));
    let mut refreshing_cron = false;
    let mut observations = rt.observations.take();
    let mut awaiting_ack = false;
    let (stop_probe, signal) = channels.external_cancel.child();
    if model.start.interactive {
        let host = rt.host.clone();
        jobs.tasks
            .spawn(async move { Msg::UpgradeHint(host.upgrade_hint(signal).await) });
    }
    let mut external = false;
    let mut status = interval(channels.status_bar_period);
    let mut animation = None;
    let mut previous = None;
    let protected = if rt.options.no_save {
        rt.protected_dirs.as_slice()
    } else {
        &[]
    };
    let log = if rt.options.no_save && protected.len() < 3 {
        None
    } else {
        KeyLog::open(rt.keylog.as_deref(), protected).ok().flatten()
    };
    model.start.log_keys = log.is_some();
    let mut last_announced_sub_sid: Option<String> = None;
    let result = async {
        let mut next = Some(Msg::Start);
        loop {
            let mut msg = if let Some(msg) = next.take() {
                msg
            } else {
                let period = if model.welcome() && model.frame < 4 {
                    Some(Duration::from_millis(150))
                } else if model.busy() {
                    Some(Duration::from_millis(120))
                } else {
                    None
                };
                if previous != period {
                    animation = period.map(interval);
                    previous = period;
                }
                let next_msg = loop_driver::select_message(
                    &mut channels,
                    &mut jobs.active,
                    &mut jobs.tasks,
                    &mut status,
                    &mut animation,
                    &mut external,
                    true,
                    |e| Msg::Failed(e.to_string()),
                );
                let result = tokio::select! {
                    msg = next_msg => msg,
                    notice = async { observations.as_mut().expect("observation receiver").recv().await },
                        if observations.is_some() => match notice {
                        Some(value) => Some(Msg::Observed(value)),
                        None => {
                            observations = None;
                            None
                        }
                    },
                    _ = cron_refresh.tick(), if cron.is_some() && !refreshing_cron => {
                        let cron = cron.as_ref().expect("cron provider").clone();
                        refreshing_cron = true;
                        jobs.tasks.spawn(async move {
                            cron.refresh().await;
                            Msg::CronRefreshed
                        });
                        None
                    }
                };
                let Some(msg) = result else {
                    continue;
                };
                msg
            };
            if matches!(msg, Msg::Core(CoreMsg::StreamEnded)) {
                let Some(turn) = model.streaming_turn() else {
                    continue;
                };
                let agent = rt.options.agent.clone();
                let host = rt.host.clone();
                jobs.tasks.spawn(async move {
                    agent.wait_idle().await;
                    let version = host.turn_version();
                    match host.sync_idle() {
                        Some(sync) => Msg::IdleSynced(turn, version, sync),
                        None => Msg::Idle(turn, version),
                    }
                });
                continue;
            }
            if matches!(msg, Msg::CronRefreshed) {
                refreshing_cron = false;
            }
            if let Msg::Failed(e) = msg {
                return Err(io::Error::other(e));
            }
            if matches!(msg, Msg::GoalJudged(..)) && channels.external_cancel.is_cancelled() {
                continue;
            }
            if let Msg::CommandDone(id, _) = &msg {
                jobs.commands.remove(id);
            }
            let (now, utc) = (rt.clock)();
            model.now = now;
            model.start.status.unix_seconds = utc;
            let size = terminal.terminal_size().map_err(backend_error)?;
            model.width = size.width;
            model.height = size.height;
            if let Some(usage) = rt.host.usage() {
                model.start.usage = usage;
            }
            if let Msg::Predicted(id, _) | Msg::Recorded(id, _) = &msg
                && model.prediction.as_ref().is_some_and(|p| p.id == *id)
            {
                model.start.turn_version = rt.host.turn_version();
            }
            if rt.input_ack.is_some() && matches!(&msg, Msg::Core(CoreMsg::Key(_))) {
                awaiting_ack = true;
            }
            if let Msg::Core(CoreMsg::M4Wake(ref mut wake)) = msg
                && wake.source == "subagent"
                && wake.summary.is_empty()
                && let Some(sub) = &rt.options.m4_slots.subagents
                && let Some(latest) = sub.latest_pending_notice()
                && last_announced_sub_sid.as_deref() != Some(latest.sub_sid.as_str())
            {
                last_announced_sub_sid = Some(latest.sub_sid.clone());
                wake.summary = format!(
                    "  ⤴ background agent {}: {} — send any message to ingest the result",
                    latest.status,
                    truncate_one_line(&latest.description, 60)
                );
            }
            let mut effects = VecDeque::from(model.update(msg));
            let mut quit = false;
            while let Some(effect) = effects.pop_front() {
                if matches!(effect, Effect::Quit) {
                    quit = true;
                    break;
                }
                if let Some(reply) = jobs.execute(
                    effect,
                    &rt,
                    &channels.external_cancel,
                    log.as_ref(),
                    terminal,
                    out,
                )? {
                    for effect in model.update(reply).into_iter().rev() {
                        effects.push_front(effect)
                    }
                }
            }
            jobs.flush(terminal, model.theme()).map_err(backend_error)?;
            if quit {
                break;
            }
            if let Some(sub) = &rt.options.m4_slots.subagents {
                let (active, bg_done) = sub.badge_counts();
                model.start.status.agents = active;
                model.start.status.bg_done = bg_done;
                if bg_done == 0 {
                    last_announced_sub_sid = None;
                }
            }
            model.start.status.cron = cron.as_ref().and_then(|provider| provider.badge_text());
            loop_driver::render_model(terminal, model).map_err(backend_error)?;
            if awaiting_ack
                && jobs.commands.is_empty()
                && model.deferred.is_none()
                && !model.goal.writing()
                && !model.goal.judging()
                && (!model.busy() || model.ui.modals.target().is_some())
                && let Some(tx) = &rt.input_ack
            {
                let _ = tx.send(());
                awaiting_ack = false;
            }
        }
        Ok(())
    }
    .await;
    model.ui.modals.clear();
    model.ui.clear_secret();
    jobs.stop();
    stop_probe.cancel();
    drop(observations);
    loop_driver::shutdown(
        &mut channels,
        &mut jobs.active,
        Some(rt.options.agent.as_ref()),
        |event| {
            // The ledger may have committed a turn just before cancellation.
            // Consume its events without scheduling new prompts or predictions.
            let (now, utc) = (rt.clock)();
            model.update(Msg::Time(now, utc));
            if let Some(usage) = rt.host.usage() {
                model.update(Msg::Usage(usage));
            }
            for effect in model.update(CoreMsg::AgentEvent(event).into()) {
                if let Effect::Commit(block) = effect {
                    jobs.pending.push_back(block);
                }
            }
        },
    )
    .await;
    while let Some(done) = jobs.tasks.join_next().await {
        if let Ok(Msg::GoalWritten(token, Err(err))) = done {
            jobs.pending
                .push_back(model.goal.shutdown_write_error(&token, &err));
        }
    }
    if let Some(provider) = &rt.options.m4_slots.goal {
        if let Some(condition) = model.goal.shutdown_condition()
            && let Err(err) = provider
                .set_goal(model.start.session_id.clone(), condition.into())
                .await
        {
            jobs.pending
                .push_back(crate::goal::goal_write_error(condition.is_empty(), &err));
        }
        provider.set_active(false);
    }
    if let Some(usage) = rt.host.usage() {
        model.update(Msg::Usage(usage));
    }
    if model.stream.started.is_some() {
        let view = model.view();
        jobs.pending
            .extend(model.stream.close((rt.clock)().0, view));
    }
    result?;
    jobs.flush(terminal, model.theme()).map_err(backend_error)
}

/// Load once at startup or at an explicit reload point. The host routes the
/// buffered diagnostics through its notice channel after the terminal is ready.
pub fn load_keys(paths: &arbitrate_core::paths::Paths) -> (Msg, String) {
    let mut warnings = Vec::new();
    let (keys, _) = arbitrate_core::keymap::load(&paths.user_keybindings(), &mut warnings);
    (
        Msg::Keys(Arc::new(keys)),
        String::from_utf8_lossy(&warnings).into_owned(),
    )
}
