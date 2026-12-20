//! Multi-source `tokio::select!` event loop, dedicated blocking terminal reader,
//! cancellation-safe approval/ask-user adapters, and two-stage signal coordinator.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use arbitrate_agent::Event;
use arbitrate_tools::askuser::{SingleAskCallback, SingleAskFuture};
use arbitrate_tools::callbacks::{
    ApprovalCallback, ApprovalDecision, ApprovalFuture, ApprovalRequest, AskAnswer, AskQuestion,
    AskUserCallback, AskUserFuture,
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use crossterm::event::{self, Event as CrosstermEvent, KeyEvent};
use ratatui::backend::Backend;
use tokio::sync::{mpsc, oneshot};

pub use crate::elm::BatchProgress;
use crate::elm::{
    AppModel, CoreEffect, CoreMsg, M4WakeEvent, PendingApproval, PendingBatchAsk, PendingSingleAsk,
};
use crate::ports::AgentHandle;
use crate::terminal::{InlineTerminal, RestoreCoordinator};

/// Capacity of the bounded channel from the dedicated terminal reader thread.
pub const TERMINAL_EVENT_CHANNEL_CAPACITY: usize = 128;

/// Normalized terminal input event pushed from the blocking OS reader thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalInput {
    Key(KeyEvent),
    Paste(String),
    Resize { width: u16, height: u16 },
}

/// Result of a single bounded poll from a [`BlockingInputSource`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputPoll {
    Ready(TerminalInput),
    Timeout,
    Closed,
}

/// Injectable blocking reader interface for the dedicated OS input thread.
pub trait BlockingInputSource: Send + 'static {
    /// Poll up to `timeout` and return an event, timeout, or terminal disconnect.
    fn poll_next(&mut self, timeout: Duration) -> InputPoll;
}

/// Real crossterm blocking event reader (never uses `event-stream`).
#[derive(Debug, Default)]
pub struct CrosstermInputSource;

impl BlockingInputSource for CrosstermInputSource {
    fn poll_next(&mut self, timeout: Duration) -> InputPoll {
        match event::poll(timeout) {
            Ok(true) => match event::read() {
                Ok(CrosstermEvent::Key(key)) => InputPoll::Ready(TerminalInput::Key(key)),
                Ok(CrosstermEvent::Paste(text)) => InputPoll::Ready(TerminalInput::Paste(text)),
                Ok(CrosstermEvent::Resize(width, height)) => {
                    InputPoll::Ready(TerminalInput::Resize { width, height })
                }
                Ok(_) => InputPoll::Timeout,
                Err(_) => InputPoll::Closed,
            },
            Ok(false) => InputPoll::Timeout,
            Err(_) => InputPoll::Closed,
        }
    }
}

/// Handle to the dedicated OS thread reading terminal events.
///
/// Shutdown sequence:
/// 1. Set `stop = true`
/// 2. Close/drop the `mpsc::Receiver` so a thread blocked in `blocking_send` on a full
///    bounded queue wakes up immediately
/// 3. Join the OS thread inside `tokio::task::spawn_blocking`
pub struct InputReaderHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl InputReaderHandle {
    /// Spawn the dedicated OS reader thread with a bounded channel of capacity 128.
    pub fn spawn<S: BlockingInputSource>(
        mut source: S,
        poll_timeout: Duration,
    ) -> (mpsc::Receiver<TerminalInput>, Self) {
        let (tx, rx) = mpsc::channel(TERMINAL_EVENT_CHANNEL_CAPACITY);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let join = thread::Builder::new()
            .name("arbitrate-tui-input".into())
            .spawn(move || {
                while !stop_thread.load(Ordering::Acquire) {
                    match source.poll_next(poll_timeout) {
                        InputPoll::Ready(input) => {
                            if tx.blocking_send(input).is_err() {
                                break;
                            }
                        }
                        InputPoll::Timeout => continue,
                        InputPoll::Closed => break,
                    }
                }
            })
            .expect("spawn terminal input reader thread");
        (
            rx,
            Self {
                stop,
                join: Some(join),
            },
        )
    }

    /// Signal the reader thread to stop, close `rx` to wake a full-queue sender,
    /// and join on a blocking thread pool worker.
    pub async fn shutdown(mut self, rx: &mut Option<mpsc::Receiver<TerminalInput>>) {
        self.stop.store(true, Ordering::Release);
        if let Some(mut receiver) = rx.take() {
            receiver.close();
            drop(receiver);
        }
        if let Some(handle) = self.join.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = handle.join();
            })
            .await;
        }
    }
}

impl Drop for InputReaderHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// Shared current-turn cancellation slot updated by the TUI loop at turn boundaries.
/// Allows existing tool callbacks to keep their exact signatures while observing
/// per-turn cancellation cleanly.
#[derive(Clone)]
pub struct TurnCancelSlot {
    current: Arc<RwLock<CancelSignal>>,
}

impl TurnCancelSlot {
    pub fn new(initial: CancelSignal) -> Self {
        Self {
            current: Arc::new(RwLock::new(initial)),
        }
    }

    pub fn set(&self, signal: CancelSignal) {
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = signal;
    }

    pub fn current(&self) -> CancelSignal {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Bridges [`ApprovalCallback`] onto a bounded UI channel while respecting turn cancellation.
pub struct ChannelApprovalAdapter {
    tx: mpsc::Sender<PendingApproval>,
    turn_cancel: TurnCancelSlot,
}

impl ChannelApprovalAdapter {
    pub fn new(tx: mpsc::Sender<PendingApproval>, turn_cancel: TurnCancelSlot) -> Self {
        Self { tx, turn_cancel }
    }
}

impl ApprovalCallback for ChannelApprovalAdapter {
    fn approve<'a>(&'a self, request: &'a ApprovalRequest) -> ApprovalFuture<'a> {
        let request = request.clone();
        let tx = self.tx.clone();
        let cancel = self.turn_cancel.current();
        Box::pin(async move {
            let deny = || {
                Ok(ApprovalDecision::Deny {
                    reason: Some("cancelled".into()),
                })
            };
            if cancel.is_cancelled() {
                return deny();
            }
            let (reply_tx, reply_rx) = oneshot::channel();
            let pending = PendingApproval {
                request,
                reply: reply_tx,
            };
            let send_ok = tokio::select! {
                biased;
                () = cancel.cancelled() => return deny(),
                res = tx.send(pending) => res.is_ok(),
            };
            if !send_ok {
                return deny();
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => deny(),
                reply = reply_rx => match reply {
                    Ok(decision) => Ok(decision),
                    Err(_) => deny(),
                }
            }
        })
    }
}

/// Bridges [`SingleAskCallback`] onto a bounded UI channel while respecting turn cancellation.
pub struct ChannelSingleAskAdapter {
    tx: mpsc::Sender<PendingSingleAsk>,
    turn_cancel: TurnCancelSlot,
}

impl ChannelSingleAskAdapter {
    pub fn new(tx: mpsc::Sender<PendingSingleAsk>, turn_cancel: TurnCancelSlot) -> Self {
        Self { tx, turn_cancel }
    }
}

fn cancelled_answer() -> AskAnswer {
    AskAnswer {
        chosen_ids: Vec::new(),
        free_text: String::new(),
        cancelled: true,
    }
}

impl SingleAskCallback for ChannelSingleAskAdapter {
    fn ask_one<'a>(&'a self, question: &'a AskQuestion) -> SingleAskFuture<'a> {
        let question = question.clone();
        let tx = self.tx.clone();
        let cancel = self.turn_cancel.current();
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Ok(cancelled_answer());
            }
            let (reply_tx, reply_rx) = oneshot::channel();
            let pending = PendingSingleAsk {
                question,
                reply: reply_tx,
            };
            let send_ok = tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok(cancelled_answer()),
                res = tx.send(pending) => res.is_ok(),
            };
            if !send_ok {
                return Ok(cancelled_answer());
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => Ok(cancelled_answer()),
                reply = reply_rx => Ok(reply.unwrap_or_else(|_| cancelled_answer())),
            }
        })
    }
}

/// Bridges [`AskUserCallback`] (batch v2) onto a bounded UI channel with cancellation safety.
/// Each call constructs its own [`BatchProgress`] and delivers it inside [`PendingBatchAsk`],
/// preventing cross-talk between queued or concurrent batches and keeping pure Elm models self-contained.
pub struct ChannelBatchAskAdapter {
    tx: mpsc::Sender<PendingBatchAsk>,
    turn_cancel: TurnCancelSlot,
}

impl ChannelBatchAskAdapter {
    pub fn new(tx: mpsc::Sender<PendingBatchAsk>, turn_cancel: TurnCancelSlot) -> Self {
        Self { tx, turn_cancel }
    }
}

impl AskUserCallback for ChannelBatchAskAdapter {
    fn ask<'a>(&'a self, questions: &'a [AskQuestion]) -> AskUserFuture<'a> {
        let questions = questions.to_vec();
        let total = questions.len();
        let tx = self.tx.clone();
        let cancel = self.turn_cancel.current();
        Box::pin(async move {
            let batch_progress = BatchProgress::default();
            if cancel.is_cancelled() {
                return Ok(batch_progress.finish_cancelled(total));
            }
            let (reply_tx, reply_rx) = oneshot::channel();
            let pending = PendingBatchAsk {
                questions,
                progress: batch_progress.clone(),
                reply: reply_tx,
            };
            let send_ok = tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok(batch_progress.finish_cancelled(total)),
                res = tx.send(pending) => res.is_ok(),
            };
            if !send_ok {
                return Ok(batch_progress.finish_cancelled(total));
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => Ok(batch_progress.finish_cancelled(total)),
                reply = reply_rx => match reply {
                    Ok(mut answers) => {
                        answers.truncate(total);
                        while answers.len() < total {
                            answers.push(cancelled_answer());
                        }
                        Ok(answers)
                    }
                    Err(_) => Ok(batch_progress.finish_cancelled(total)),
                }
            }
        })
    }
}

/// Channels and timers wired into [`run_event_loop`].
pub struct LoopChannels {
    pub terminal_rx: Option<mpsc::Receiver<TerminalInput>>,
    pub input_reader: Option<InputReaderHandle>,
    pub approval_rx: Option<mpsc::Receiver<PendingApproval>>,
    pub single_ask_rx: Option<mpsc::Receiver<PendingSingleAsk>>,
    pub batch_ask_rx: Option<mpsc::Receiver<PendingBatchAsk>>,
    pub notice_rx: Option<mpsc::Receiver<String>>,
    pub m4_wake_rx: Option<mpsc::Receiver<M4WakeEvent>>,
    pub external_cancel: CancelSignal,
    pub status_bar_period: Duration,
    pub banner_period: Option<Duration>,
}

impl LoopChannels {
    pub fn minimal(external_cancel: CancelSignal) -> Self {
        Self {
            terminal_rx: None,
            input_reader: None,
            approval_rx: None,
            single_ask_rx: None,
            batch_ask_rx: None,
            notice_rx: None,
            m4_wake_rx: None,
            external_cancel,
            status_bar_period: Duration::from_secs(60),
            banner_period: None,
        }
    }
}

/// Active agent turn stream tracked by the event loop.
pub struct ActiveTurn {
    pub events: mpsc::Receiver<Event>,
    pub cancel: CancelSource,
}

/// Run the multi-source `tokio::select!` event loop against an [`AppModel`] and [`InlineTerminal`].
///
/// Closed optional channels are disabled (`None`) to prevent busy-looping.
/// Blocking effects run on `tokio::task::spawn_blocking` and deliver their result back as
/// [`CoreMsg::EffectCompleted`].
pub async fn run_event_loop<B, M>(
    terminal: &mut InlineTerminal<B>,
    model: &mut M,
    agent: Option<&dyn AgentHandle>,
    mut active_turn: Option<ActiveTurn>,
    mut channels: LoopChannels,
) -> Result<(), B::Error>
where
    B: Backend,
    M: AppModel<Msg = CoreMsg, Effect = CoreEffect>,
{
    let mut tasks = tokio::task::JoinSet::new();
    let mut status_interval = tokio::time::interval(channels.status_bar_period);
    status_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Consume the immediate first tick so callers see periodic ticks.
    status_interval.tick().await;

    let mut banner_interval = channels.banner_period.map(|period| {
        let mut iv = tokio::time::interval(period);
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        iv
    });
    if let Some(iv) = &mut banner_interval {
        iv.tick().await;
    }

    let mut external_cancelled = false;
    let mut should_quit = false;

    let result = async {
        render_model(terminal, model)?;

        while !should_quit {
            let msg = select_message(
                &mut channels,
                &mut active_turn,
                &mut tasks,
                &mut status_interval,
                &mut banner_interval,
                &mut external_cancelled,
                false,
                |_| CoreMsg::BackgroundNotice("background task failed".into()),
            )
            .await;
            if matches!(msg, Some(CoreMsg::StreamEnded))
                && let Some(agent) = agent
            {
                agent.wait_idle().await;
            }
            if let Some(msg) = msg {
                let effects = model.update(msg);
                for effect in effects {
                    match effect {
                        CoreEffect::CommitScrollback(lines) => {
                            terminal.commit_scrollback(&lines)?;
                        }
                        CoreEffect::CancelActiveTurn => {
                            if let Some(turn) = &active_turn {
                                turn.cancel.cancel();
                            }
                            if let Some(agent) = agent {
                                agent.cancel();
                            }
                        }
                        CoreEffect::RunBlocking { tag, work } => {
                            tasks.spawn_blocking(move || CoreMsg::EffectCompleted {
                                tag,
                                payload: work(),
                            });
                        }
                        CoreEffect::Quit => {
                            should_quit = true;
                        }
                    }
                }
                render_model(terminal, model)?;
            }
        }

        Ok(())
    }
    .await;
    shutdown(&mut channels, &mut active_turn, agent, |_| {}).await;
    while tasks.join_next().await.is_some() {}
    result
}

pub(crate) async fn shutdown(
    channels: &mut LoopChannels,
    active_turn: &mut Option<ActiveTurn>,
    agent: Option<&dyn AgentHandle>,
    mut drained: impl FnMut(Event),
) {
    if let Some(turn) = active_turn.as_ref() {
        turn.cancel.cancel();
    }
    // Whole-loop shutdown: stop input reader first (closing rx wakes any full-queue sender),
    // drop interactive channels BEFORE draining active_turn so any tool blocked on approval/ask
    // wakes up via both cancellation and channel disconnect, then drain & wait_idle.
    if let Some(reader) = channels.input_reader.take() {
        reader.shutdown(&mut channels.terminal_rx).await;
    } else if let Some(mut rx) = channels.terminal_rx.take() {
        rx.close();
    }

    drop(channels.approval_rx.take());
    drop(channels.single_ask_rx.take());
    drop(channels.batch_ask_rx.take());
    drop(channels.notice_rx.take());
    drop(channels.m4_wake_rx.take());

    if let Some(mut turn) = active_turn.take() {
        turn.cancel.cancel();
        if let Some(agent) = agent {
            agent.cancel();
        }
        while let Some(event) = turn.events.recv().await {
            drained(event);
        }
        if let Some(agent) = agent {
            agent.wait_idle().await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn select_message<M: From<CoreMsg> + 'static>(
    channels: &mut LoopChannels,
    active_turn: &mut Option<ActiveTurn>,
    tasks: &mut tokio::task::JoinSet<M>,
    status_interval: &mut tokio::time::Interval,
    banner_interval: &mut Option<tokio::time::Interval>,
    external_cancelled: &mut bool,
    eof_quits: bool,
    on_error: impl FnOnce(tokio::task::JoinError) -> M,
) -> Option<M> {
    let msg = tokio::select! {
        () = channels.external_cancel.cancelled(), if !*external_cancelled => {
            *external_cancelled = true;
            Some(CoreMsg::ExternalCancel)
        }
        maybe = recv_opt(&mut channels.terminal_rx), if channels.terminal_rx.is_some() => {
            match maybe {
                Some(TerminalInput::Key(k)) => Some(CoreMsg::Key(k)),
                Some(TerminalInput::Paste(p)) => Some(CoreMsg::Paste(p)),
                Some(TerminalInput::Resize { width, height }) => {
                    Some(CoreMsg::Resize { width, height })
                }
                None => {
                    channels.terminal_rx = None;
                    if eof_quits {Some(CoreMsg::ExternalCancel)}else{None}
                }
            }
        }
        maybe = recv_turn(active_turn), if active_turn.is_some() => {
            match maybe {
                Some(event) => Some(CoreMsg::AgentEvent(event)),
                None => {
                    if let Some(turn) = active_turn.take() {
                        turn.cancel.cancel();
                    }
                    Some(CoreMsg::StreamEnded)
                }
            }
        }
        maybe = recv_opt(&mut channels.approval_rx), if channels.approval_rx.is_some() => {
            match maybe {
                Some(req) => Some(CoreMsg::ApprovalRequested(req)),
                None => {
                    channels.approval_rx = None;
                    None
                }
            }
        }
        maybe = recv_opt(&mut channels.single_ask_rx), if channels.single_ask_rx.is_some() => {
            match maybe {
                Some(req) => Some(CoreMsg::SingleAskRequested(req)),
                None => {
                    channels.single_ask_rx = None;
                    None
                }
            }
        }
        maybe = recv_opt(&mut channels.batch_ask_rx), if channels.batch_ask_rx.is_some() => {
            match maybe {
                Some(req) => Some(CoreMsg::BatchAskRequested(req)),
                None => {
                    channels.batch_ask_rx = None;
                    None
                }
            }
        }
        maybe = recv_opt(&mut channels.notice_rx), if channels.notice_rx.is_some() => {
            match maybe {
                Some(note) => Some(CoreMsg::BackgroundNotice(note)),
                None => {
                    channels.notice_rx = None;
                    None
                }
            }
        }
        maybe = recv_opt(&mut channels.m4_wake_rx), if channels.m4_wake_rx.is_some() => {
            match maybe {
                Some(wake) => Some(CoreMsg::M4Wake(wake)),
                None => {
                    channels.m4_wake_rx = None;
                    None
                }
            }
        }
        Some(result) = tasks.join_next(), if !tasks.is_empty() => {return Some(result.unwrap_or_else(on_error));}
        _ = status_interval.tick() => Some(CoreMsg::StatusBarTick),
        _ = tick_opt(banner_interval), if banner_interval.is_some() => {
            Some(CoreMsg::BannerTick)
        }
    };

    msg.map(M::from)
}

pub(crate) fn render_model<B, M>(
    terminal: &mut InlineTerminal<B>,
    model: &M,
) -> Result<(), B::Error>
where
    B: Backend,
    M: AppModel,
{
    let size = terminal.terminal_size()?;
    if size.width == 0 || size.height == 0 {
        return Ok(());
    }
    let desired = model.desired_height(size.width, size.height);
    let _ = terminal.draw_frame(desired, |frame| model.render(frame))?;
    Ok(())
}

async fn recv_opt<T>(rx: &mut Option<mpsc::Receiver<T>>) -> Option<T> {
    match rx {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

async fn recv_turn(turn: &mut Option<ActiveTurn>) -> Option<Event> {
    match turn {
        Some(active) => active.events.recv().await,
        None => std::future::pending().await,
    }
}

async fn tick_opt(interval: &mut Option<tokio::time::Interval>) {
    match interval {
        Some(iv) => {
            iv.tick().await;
        }
        None => std::future::pending().await,
    }
}

/// Two-stage external signal handler (runs on a normal Rust task, never in a C signal handler).
///
/// - First signal: cancels `graceful_cancel` so the event loop shuts down cleanly.
/// - Second signal: immediately restores the terminal via `coordinator.restore_best_effort()`
///   and then invokes `force_exit(130)` without waiting on `Drop` or a blocked event loop.
pub async fn run_signal_coordinator<F>(
    mut signals: mpsc::Receiver<()>,
    graceful_cancel: CancelSource,
    coordinator: Arc<RestoreCoordinator>,
    force_exit: F,
) where
    F: FnOnce(i32) + Send + 'static,
{
    if signals.recv().await.is_none() {
        return;
    }
    graceful_cancel.cancel();

    if signals.recv().await.is_some() {
        // Run restoration on a blocking thread so if another thread is currently in
        // `Restoring`, we wait for it to finish cleanly before invoking `force_exit`.
        let _ = tokio::task::spawn_blocking(move || {
            coordinator.restore_best_effort();
        })
        .await;
        force_exit(130);
    }
}
