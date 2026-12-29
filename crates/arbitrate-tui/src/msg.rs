//! Typed messages and ordered effects of the interactive runtime.
use crate::{
    elm::CoreMsg,
    model::{Mode, Startup},
    ports::{Clipboard, PredictionToken, Prepared, Submission},
    render::Block,
    statusbar::UsageSnapshot,
};
use arbitrate_core::keymap::KeyMap;
use crossterm::event::KeyEvent;
use ratatui::text::Line;
use std::{path::PathBuf, sync::Arc, time::Duration};

/// Identity of a goal request within a session and completed work round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalToken {
    pub session_id: String,
    pub generation: u64,
    pub turn_version: u64,
    pub request: u64,
}

/// Identity captured when the active stream enters the wait-idle barrier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamingTurn {
    pub session_id: String,
    pub submission: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    Help,
    Approval,
    Batch,
    Single,
    Memory,
    Skill,
    Secret,
    Picker,
    Branch,
    Chat,
}
impl Target {
    pub fn editable(self) -> bool {
        matches!(
            self,
            Self::Memory | Self::Secret | Self::Branch | Self::Chat
        )
    }
}

#[derive(Debug)]
pub enum Intent {
    Command(String),
    Picker(String),
    Help,
    Key(Target, KeyEvent),
    Paste(Target, Clipboard),
    Callback(CoreMsg),
}

pub enum Msg {
    UpgradeHint(Option<String>),
    CommandDone(u64, Result<crate::ports::CommandResult, String>),
    Observed(arbitrate_agent::memory_hook::ObserveResult),
    SettingChanged(Setting, Result<(), String>),
    Core(CoreMsg),
    Start,
    Time(Duration, i64),
    Usage(UsageSnapshot),
    Keys(Arc<KeyMap>),
    Panel(Target, Option<Vec<Line<'static>>>),
    PlanPanel(Vec<Line<'static>>),
    Switch(Box<Startup>),
    Prepared(u64, Result<Prepared, String>),
    Started(u64, Result<String, String>),
    ModeChanged(Mode, Result<(), String>),
    Idle(StreamingTurn, u64),
    IdleSynced(StreamingTurn, u64, crate::ports::IdleSync),
    CronRefreshed,
    SessionNotified,
    Scanned(u64, Vec<String>),
    Captured(u64, Option<Clipboard>),
    Predicted(u64, Option<(PredictionToken, String)>),
    Recorded(u64, bool),
    GoalWritten(GoalToken, Result<(), String>),
    GoalJudged(GoalToken, Result<arbitrate_agent::goal::Verdict, String>),
    GoalSubmit(GoalToken, String),
    Failed(String),
}
impl From<CoreMsg> for Msg {
    fn from(m: CoreMsg) -> Self {
        Self::Core(m)
    }
}

#[derive(Debug)]
pub enum Setting {
    Model(String),
    Effort(String),
}
#[derive(Debug)]
pub enum Effect {
    Reply(crate::modal::ModalReply),
    Command(u64, crate::ports::CommandRequest),
    Set(Setting),
    CancelCommand(u64),
    Commit(Block),
    Prepare(u64, Submission),
    Dispatch(u64, Prepared),
    Cancel,
    Quit,
    Revoke,
    Clear,
    Bell,
    Log(KeyEvent),
    Intent(Intent),
    ChangeMode(Mode),
    Scan(u64, PathBuf),
    Capture(u64),
    CancelCapture,
    Predict(u64),
    Record(u64, PredictionToken, String),
    CancelPrediction,
    GoalActive(bool),
    GoalWrite(GoalToken, String),
    GoalJudge(GoalToken, String, arbitrate_agent::goal::TurnResult),
    CancelGoalJudge,
    GoalSubmit(GoalToken, String),
    NotifySession(String, arbitrate_agent::Notification),
}
