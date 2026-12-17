//! Pure Elm architecture core traits and message/effect primitives.

use std::fmt;
use std::sync::{Arc, Mutex};

use arbitrate_agent::Event;
use arbitrate_tools::callbacks::{ApprovalDecision, ApprovalRequest, AskAnswer, AskQuestion};
use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::text::Line;
use tokio::sync::oneshot;

/// Pure synchronous state-machine contract for interactive TUI models.
///
/// Implementations must keep [`AppModel::update`] free of `.await` and blocking I/O;
/// all side effects are returned as values in [`AppModel::Effect`] and executed by the
/// async loop driver.
pub trait AppModel {
    type Msg: Send + 'static;
    type Effect: Send + 'static;

    fn update(&mut self, msg: Self::Msg) -> Vec<Self::Effect>;
    fn desired_height(&self, width: u16, max_height: u16) -> u16;
    fn render(&self, frame: &mut Frame<'_>);
}

/// Pending permission approval forwarded from an agent tool call into the UI.
pub struct PendingApproval {
    pub request: ApprovalRequest,
    pub reply: oneshot::Sender<ApprovalDecision>,
}

impl fmt::Debug for PendingApproval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingApproval")
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

/// Pending single interactive question forwarded from `ask_user` v1 callback.
pub struct PendingSingleAsk {
    pub question: AskQuestion,
    pub reply: oneshot::Sender<AskAnswer>,
}

impl fmt::Debug for PendingSingleAsk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingSingleAsk")
            .field("question", &self.question)
            .finish_non_exhaustive()
    }
}

/// Per-batch progress handle carried inside [`PendingBatchAsk`] so an Elm UI can record
/// answered questions independently per batch; if cancelled mid-batch, answered items are
/// preserved and remaining items are marked cancelled.
#[derive(Clone, Default)]
pub struct BatchProgress {
    answers: Arc<Mutex<Vec<AskAnswer>>>,
}

impl BatchProgress {
    pub fn push_answer(&self, answer: AskAnswer) {
        self.answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(answer);
    }

    pub fn finish_cancelled(&self, total: usize) -> Vec<AskAnswer> {
        let mut out = self
            .answers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        out.truncate(total);
        while out.len() < total {
            out.push(AskAnswer {
                chosen_ids: Vec::new(),
                free_text: String::new(),
                cancelled: true,
            });
        }
        out
    }
}

/// Pending multi-question batch forwarded from `ask_user` v2 callback.
pub struct PendingBatchAsk {
    pub questions: Vec<AskQuestion>,
    pub progress: BatchProgress,
    pub reply: oneshot::Sender<Vec<AskAnswer>>,
}

impl fmt::Debug for PendingBatchAsk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingBatchAsk")
            .field("questions", &self.questions)
            .finish_non_exhaustive()
    }
}

/// Wake-up notification emitted by M4 placeholder channels (e.g. subagent completion).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M4WakeEvent {
    pub source: String,
    pub summary: String,
}

/// Core message primitives routed through the event loop into an [`AppModel`].
#[derive(Debug)]
pub enum CoreMsg {
    Key(KeyEvent),
    Paste(String),
    Resize { width: u16, height: u16 },
    AgentEvent(Event),
    StreamEnded,
    ApprovalRequested(PendingApproval),
    SingleAskRequested(PendingSingleAsk),
    BatchAskRequested(PendingBatchAsk),
    StatusBarTick,
    BannerTick,
    BackgroundNotice(String),
    M4Wake(M4WakeEvent),
    ExternalCancel,
    EffectCompleted { tag: &'static str, payload: String },
}

/// Core side-effect primitives returned by [`AppModel::update`].
pub enum CoreEffect {
    CommitScrollback(Vec<Line<'static>>),
    CancelActiveTurn,
    RunBlocking {
        tag: &'static str,
        work: Box<dyn FnOnce() -> String + Send + 'static>,
    },
    Quit,
}

impl fmt::Debug for CoreEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CommitScrollback(lines) => f
                .debug_tuple("CommitScrollback")
                .field(&lines.len())
                .finish(),
            Self::CancelActiveTurn => f.write_str("CancelActiveTurn"),
            Self::RunBlocking { tag, .. } => {
                f.debug_struct("RunBlocking").field("tag", tag).finish()
            }
            Self::Quit => f.write_str("Quit"),
        }
    }
}
