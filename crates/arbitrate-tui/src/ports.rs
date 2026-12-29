//! Cross-layer port traits shared by M3 Plans 2–5 and M4 placeholder slots.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use arbitrate_agent::agent::SummaryError;
use arbitrate_agent::{Event, Notification};
use arbitrate_core::types::{FilePart, ImagePart, Message, Usage};
use arbitrate_tools::cancel::CancelSignal;
use tokio::sync::mpsc;

/// Local boxed future alias for object-safe async port traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Release metadata returned by [`UpgradeService::check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: String,
    pub notes: String,
}

/// Options controlling an explicit upgrade run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpgradeRunOpts {
    pub allow_dev: bool,
    pub dry_run: bool,
}

/// Result of a completed upgrade run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeOutcome {
    AlreadyLatest { current: String },
    DryRunVerified { from: String, to: String },
    Upgraded { from: String, to: String },
}

/// Structured error surfaced by [`UpgradeService`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeError {
    Unconfigured,
    ForbiddenChannel(String),
    DevBuildBlocked(String),
    Cancelled,
    Network(String),
    Verification(String),
    PermissionDenied(String),
    Other(String),
}

impl fmt::Display for UpgradeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unconfigured => f.write_str("upgrade channel is not configured"),
            Self::ForbiddenChannel(msg) => write!(f, "forbidden upgrade channel: {msg}"),
            Self::DevBuildBlocked(msg) => write!(f, "dev build upgrade blocked: {msg}"),
            Self::Cancelled => f.write_str("upgrade cancelled"),
            Self::Network(msg) => write!(f, "upgrade network error: {msg}"),
            Self::Verification(msg) => write!(f, "upgrade verification error: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "upgrade permission denied: {msg}"),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for UpgradeError {}

/// Cached 24h upgrade check state bound to a release channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckCacheEntry {
    pub schema_version: u32,
    pub channel_owner: String,
    pub channel_repo: String,
    pub checked_at: i64,
    pub latest_tag: String,
}

/// Self-upgrade port shared between CLI and TUI (implemented by root `src/upgrade/` in Plan 2).
pub trait UpgradeService: Send + Sync {
    fn channel_configured(&self) -> bool;
    fn is_dev_build(&self) -> bool;
    fn check(
        &self,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<Option<ReleaseInfo>, UpgradeError>>;
    fn run(
        &self,
        opts: UpgradeRunOpts,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<UpgradeOutcome, UpgradeError>>;
    fn load_check_cache(&self) -> Option<CheckCacheEntry>;
    fn save_check_cache(&self, entry: &CheckCacheEntry) -> Result<(), String>;
}

/// Session and turn version token used to discard stale background predictions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredictionToken {
    pub session_id: String,
    pub turn_version: u64,
}

/// Minimal consumer-facing abstraction over the session agent runtime.
pub trait AgentHandle: Send + Sync {
    fn prompt(&self, text: &str, cancel: CancelSignal) -> Result<mpsc::Receiver<Event>, String>;
    fn prompt_files(
        &self,
        text: &str,
        images: Vec<ImagePart>,
        files: Vec<FilePart>,
        cancel: CancelSignal,
    ) -> Result<mpsc::Receiver<Event>, String>;
    fn messages(&self) -> Vec<Message>;
    fn reset(&self, history: Vec<Message>) -> Result<(), String>;
    fn summarise(
        &self,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<(String, Usage), SummaryError>>;
    fn set_model(&self, model: &str) -> Result<(), String>;
    fn set_effort(&self, effort: &str) -> Result<(), String>;
    fn set_mode_label(&self, label: &str) -> Result<(), String>;
    fn attach_predicted_next(&self, text: &str) -> Result<(), String>;
    fn record_prediction(
        &self,
        token: PredictionToken,
        prediction: String,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<bool, String>>;
    fn cancel(&self);
    fn wait_idle(&self) -> BoxFuture<'_, ()>;
}

/// Captured stdout, stderr, and optional error from a buffered subcommand run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapturedOutput {
    pub stdout: String,
    pub stderr: String,
    pub error: Option<String>,
}

impl CapturedOutput {
    pub fn into_blocks(self) -> Vec<crate::render::Block> {
        use crate::render::Block;
        let mut blocks = Vec::new();
        let stdout = self.stdout.trim_end_matches(['\r', '\n']);
        let stderr = self.stderr.trim_end_matches(['\r', '\n']);
        if !stdout.is_empty() {
            blocks.push(Block::Output(stdout.into()))
        }
        if !stderr.is_empty() {
            blocks.push(Block::Notice(stderr.into()))
        }
        if let Some(e) = self.error {
            blocks.push(Block::Error(e))
        }
        blocks
    }
}

/// Buffered runner for CLI leaf subcommands (`skill`, `memory`, `hooks`) safe under raw mode.
pub trait SubcommandRunner: Send + Sync {
    fn run_captured<'a>(
        &'a self,
        verb: &'a str,
        args: &'a [String],
    ) -> BoxFuture<'a, CapturedOutput>;
}

/// Persistence and detached model requests for the interactive goal loop.
pub trait GoalPanelProvider: Send + Sync {
    fn set_active(&self, active: bool);
    fn set_goal(&self, session_id: String, condition: String) -> BoxFuture<'_, Result<(), String>>;
    fn judge(
        &self,
        condition: String,
        work: arbitrate_agent::goal::TurnResult,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<arbitrate_agent::goal::Verdict, String>>;
}

/// Requested view for the interactive `/agents` command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentsQuery {
    Session,
    All,
    Types,
}

/// Non-blocking preview of the latest pending background notice for TUI wake announcements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentNoticePreview {
    pub sub_sid: String,
    pub status: String,
    pub description: String,
}

/// One row rendered by `/agents` or `/agents --all`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentRow {
    pub sub_sid: String,
    pub agent_type: String,
    pub background: bool,
    pub notified: bool,
    pub status: String,
    pub description: String,
    pub total_tokens: u64,
}

/// One definition row rendered by `/agents types`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTypeRow {
    pub name: String,
    pub origin: String,
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub description: String,
    pub shadowed: Vec<String>,
}

/// Structured result of an asynchronous `/agents` query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentsPanelView {
    Rows {
        show_all: bool,
        current_sid: String,
        rows: Vec<SubagentRow>,
        project_total: usize,
        custom_types_count: usize,
    },
    Types {
        rows: Vec<AgentTypeRow>,
    },
    Unavailable {
        message: String,
    },
}

/// M4 provider for `/agents` subagent panel, `/agents types`, wake previews, and status badges.
pub trait SubagentPanelProvider: Send + Sync {
    /// Non-blocking in-memory snapshot of `(active_count, pending_bg_done_count)`.
    fn badge_counts(&self) -> (usize, usize);
    /// Non-blocking PEEK of the latest pending background notice (never drains).
    fn latest_pending_notice(&self) -> Option<SubagentNoticePreview>;
    /// Async read-only panel query for `/agents`, `/agents --all`, or `/agents types`.
    fn query_panel(
        &self,
        query: AgentsQuery,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<AgentsPanelView, String>>;
}

/// Data rendered by the worktree panel, independent of the Git manager.
pub struct WorktreeRow {
    pub id: String,
    pub branch: String,
    pub path: std::path::PathBuf,
}

pub trait WorktreePanelProvider: Send + Sync {
    /// Read the in-memory active snapshot without accessing disk.
    fn active_count(&self) -> usize;
    fn list(&self, cancel: CancelSignal) -> BoxFuture<'_, Result<Vec<WorktreeRow>, String>>;
}

/// Supplies an asynchronously refreshed, in-memory snapshot of registered routines.
pub trait CronBadgeProvider: Send + Sync {
    fn badge_text(&self) -> Option<String>;
    fn refresh(&self) -> BoxFuture<'_, ()>;
}

/// Delivers session-completion notifications outside the terminal loop.
pub trait SessionNotifier: Send + Sync {
    fn notify_turn_complete(
        &self,
        session_id: String,
        notification: Notification,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<(), String>>;
}

/// Optional M4 extension slots; all default to `None` throughout M3.
#[derive(Clone, Default)]
pub struct M4Slots {
    pub goal: Option<Arc<dyn GoalPanelProvider>>,
    pub subagents: Option<Arc<dyn SubagentPanelProvider>>,
    pub worktrees: Option<Arc<dyn WorktreePanelProvider>>,
    pub cron: Option<Arc<dyn CronBadgeProvider>>,
    pub notifier: Option<Arc<dyn SessionNotifier>>,
}

impl M4Slots {
    pub fn is_empty(&self) -> bool {
        self.goal.is_none()
            && self.subagents.is_none()
            && self.worktrees.is_none()
            && self.cron.is_none()
            && self.notifier.is_none()
    }
}

/// Top-level dependency bundle passed into the TUI runtime.
#[derive(Clone)]
pub struct TuiOptions {
    pub agent: Arc<dyn AgentHandle>,
    pub upgrade: Option<Arc<dyn UpgradeService>>,
    pub subcommands: Option<Arc<dyn SubcommandRunner>>,
    pub m4_slots: M4Slots,
    pub session_notify_seconds: i64,
    pub no_save: bool,
}

impl TuiOptions {
    pub fn new(agent: Arc<dyn AgentHandle>) -> Self {
        Self {
            agent,
            upgrade: None,
            subcommands: None,
            m4_slots: M4Slots::default(),
            session_notify_seconds: 60,
            no_save: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Submission {
    pub text: String,
    pub images: Vec<(std::ops::Range<usize>, std::path::PathBuf)>,
}

#[derive(Clone, Debug, Default)]
pub struct Prepared {
    pub text: String,
    /// Original input with pasted image ranges masked, before host annotations.
    pub document_source: Option<String>,
    pub images: Vec<ImagePart>,
    pub files: Vec<FilePart>,
}

#[derive(Debug)]
pub enum Clipboard {
    Text(String),
    Image(std::path::PathBuf),
}

impl From<arbitrate_agent::session::PredictionToken> for PredictionToken {
    fn from(value: arbitrate_agent::session::PredictionToken) -> Self {
        Self {
            session_id: value.session_id,
            turn_version: value.turn_version,
        }
    }
}
impl From<PredictionToken> for arbitrate_agent::session::PredictionToken {
    fn from(value: PredictionToken) -> Self {
        Self {
            session_id: value.session_id,
            turn_version: value.turn_version,
        }
    }
}

/// A detached prediction, constructed while the host owns the session lock.
pub struct Prediction {
    pub token: PredictionToken,
    pub result: BoxFuture<'static, String>,
}
impl Prediction {
    pub fn detached(
        snapshot: arbitrate_agent::session::PredictionSnapshot,
        cancel: CancelSignal,
    ) -> Self {
        Self {
            token: snapshot.token.into(),
            result: Box::pin(async move {
                snapshot.predictor.suggest(&cancel, &snapshot.history).await
            }),
        }
    }
}

/// Synchronized runtime settings returned after a turn finishes and becomes idle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleSync {
    pub model: String,
    pub effort: String,
    pub error: Option<String>,
}

/// Host callbacks are short synchronous transitions unless explicitly asynchronous.
/// Prediction preparation must release the session lock before returning.
pub trait Host: Send + Sync {
    fn sync_idle(&self) -> Option<IdleSync> {
        None
    }
    fn upgrade_hint(&self, _cancel: CancelSignal) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { None })
    }
    fn command(
        &self,
        _request: CommandRequest,
        _cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<CommandResult, String>> {
        Box::pin(async { Err("command unavailable".into()) })
    }
    fn expand_images(
        &self,
        input: Submission,
        _cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<Prepared, String>> {
        Box::pin(async move {
            if !input.images.is_empty() {
                return Err("image attachments unavailable".into());
            }
            Ok(Prepared {
                text: input.text,
                ..Default::default()
            })
        })
    }
    fn expand_files(
        &self,
        input: Prepared,
        _cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<Prepared, String>> {
        Box::pin(async move { Ok(input) })
    }
    fn prediction(&self, _cancel: CancelSignal) -> Option<Prediction> {
        None
    }
    fn turn_version(&self) -> u64 {
        0
    }
    fn usage(&self) -> Option<crate::statusbar::UsageSnapshot> {
        None
    }
    fn cycle_mode(&self, _mode: crate::model::Mode) -> Result<(), String> {
        Err("mode changes unavailable".into())
    }
    fn revoke_preapproval(&self) {}
    fn clipboard(&self, _cancel: CancelSignal) -> BoxFuture<'_, Result<Option<Clipboard>, String>> {
        Box::pin(async { Ok(None) })
    }
    fn intent(&self, _intent: crate::msg::Intent) -> Option<crate::msg::Msg> {
        None
    }
}

pub(crate) fn zeroize_string(secret: &mut String) {
    // SAFETY: writing zeroes to owned UTF-8 bytes produces valid all-NUL UTF-8
    // before `clear()` resets the length to 0.
    unsafe {
        for byte in secret.as_bytes_mut() {
            std::ptr::write_volatile(byte, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    secret.clear();
}

pub struct Secret(pub String);
impl Drop for Secret {
    fn drop(&mut self) {
        zeroize_string(&mut self.0);
    }
}
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// Owned requests keep terminal state and session locks out of asynchronous jobs.
#[derive(Debug)]
pub enum CommandRequest {
    Setup {
        provider: String,
        key: Secret,
    },
    Language(String),
    Buffered {
        verb: String,
        args: Vec<String>,
    },
    Session(&'static str),
    RefreshModels,
    Diagnose {
        mode: crate::model::Mode,
        theme: crate::markdown::ThemeKind,
    },
    Checkpoint {
        verb: &'static str,
        args: Vec<String>,
    },
    SkillsUsed,
    Worktrees,
    Agents(AgentsQuery),
    Upgrade(UpgradeRunOpts),
    Review(crate::review::Request),
    DistillMemory,
    DistillSkills {
        preview: bool,
    },
    Save(Box<crate::distill_modal::DistillSave>),
}

pub enum CommandResult {
    Review(crate::review::Outcome),
    Blocks(Vec<crate::render::Block>),
    Switch(Box<crate::model::Startup>, Vec<String>),
    Submit(String),
    Memory(Vec<arbitrate_agent::distill::Candidate>),
    Skills(
        Vec<arbitrate_agent::skilldistill::SkillCandidate>,
        Vec<arbitrate_agent::skilldistill::Rejection>,
    ),
    Saved(Option<std::path::PathBuf>),
}
