#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Ask,
    Analyze,
    Execute,
    Yolo,
}

use crate::{
    agent_stream::{Stream, StreamView},
    filepicker::{CommandMenu, FileMenu, MenuCommand},
    input::Editor,
    markdown::ThemeKind,
    msg::{Effect, StreamingTurn, Target},
    ports::Submission,
    statusbar::{Status, UsageSnapshot},
    summary::Stats,
};
use arbitrate_core::{keymap::KeyMap, types::Message};
use ratatui::text::Line;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

#[derive(Clone, Default)]
pub struct Startup {
    /// Install the product command registry and handle modal input locally.
    pub interactive: bool,
    pub skills: Arc<arbitrate_state::skill::SkillSet>,
    pub plan: Option<(Vec<arbitrate_tools::tools::plan::Step>, Option<usize>)>,
    pub session_id: String,
    pub turn_version: u64,
    pub history: Vec<Message>,
    pub counts: Option<(usize, usize)>,
    pub resumed: bool,
    /// Persisted condition for the initial resume handshake.
    pub resume_goal: String,
    /// The session's provider can judge completed goal work.
    pub goal_available: bool,
    pub status: Status,
    pub usage: UsageSnapshot,
    pub cwd: PathBuf,
    pub provider: Option<String>,
    pub version: String,
    pub author: String,
    pub theme: Option<ThemeKind>,
    pub keys: Option<Arc<KeyMap>>,
    pub commands: Vec<MenuCommand>,
    pub legacy: bool,
    pub suggestions: bool,
    pub log_keys: bool,
}

pub(crate) enum Phase {
    Idle,
    Preparing(u64, Submission),
    Starting(u64, Submission),
    Streaming(u64),
}
pub(crate) enum Deferred {
    Send(Submission),
    Command(String),
    Switch(Box<Startup>),
    ProductSwitch {
        start: Box<Startup>,
        command: &'static str,
        warnings: Vec<String>,
    },
    Quit,
}
pub(crate) struct PredictionState {
    pub id: u64,
    pub edit: u64,
    pub token: crate::ports::PredictionToken,
    pub value: Option<String>,
}
pub struct Model {
    pub(crate) ui: crate::interaction::Interaction,
    pub(crate) goal: crate::goal::GoalState,
    pub start: Startup,
    pub editor: Editor,
    pub stream: Stream,
    pub suggestion: Option<String>,
    pub show_reasoning: bool,
    pub now: Duration,
    pub width: u16,
    pub height: u16,
    pub(crate) keys: Arc<KeyMap>,
    pub(crate) phase: Phase,
    pub(crate) seq: u64,
    pub(crate) edit: u64,
    pub(crate) paths: FileMenu,
    pub(crate) commands: CommandMenu,
    pub(crate) scan: u64,
    pub(crate) panels: BTreeMap<Target, Vec<Line<'static>>>,
    pub(crate) plan_panel: Vec<Line<'static>>,
    pub(crate) last_text: Option<Duration>,
    pub(crate) last: Option<Submission>,
    pub(crate) queue: Option<Submission>,
    pub(crate) steer: Option<Submission>,
    pub(crate) interrupted: bool,
    pub(crate) session_notify_after: Option<Duration>,
    pub(crate) prediction: Option<PredictionState>,
    pub(crate) deferred: Option<Deferred>,
    pub(crate) capture: Option<(u64, Target, usize)>,
    pub(crate) more_pastes: std::collections::VecDeque<String>,
    pub(crate) frame: usize,
    pub(crate) finished: bool,
    pub(crate) suggestible: bool,
}

impl Model {
    pub fn new(mut start: Startup) -> Self {
        if start.interactive {
            start.commands = crate::commands::menu_commands();
        }
        let (turns, tools) = start.counts.unwrap_or_else(|| {
            start
                .history
                .iter()
                .filter(|m| m.role == "assistant")
                .fold((0, 0), |(n, k), m| (n + 1, k + m.tool_calls.len()))
        });
        let mut stream = Stream::default();
        if let Some((steps, active)) = &start.plan {
            stream.plan_steps.clone_from(steps);
            stream.plan_current = active.map_or(-1, |i| i as isize);
        }
        stream.stats = Stats::new(turns, tools, start.resumed);
        let commands = CommandMenu::new(start.commands.clone());
        let keys = start
            .keys
            .clone()
            .unwrap_or_else(|| Arc::new(KeyMap::new_default()));
        Self {
            ui: Default::default(),
            goal: crate::goal::GoalState::new(start.resume_goal.clone()),
            start,
            editor: Editor::default(),
            stream,
            suggestion: None,
            show_reasoning: false,
            now: Duration::ZERO,
            width: 80,
            height: 24,
            keys,
            phase: Phase::Idle,
            seq: 0,
            edit: 0,
            paths: FileMenu::default(),
            commands,
            scan: 0,
            panels: BTreeMap::new(),
            plan_panel: vec![],
            last_text: None,
            last: None,
            queue: None,
            steer: None,
            interrupted: false,
            session_notify_after: None,
            prediction: None,
            deferred: None,
            capture: None,
            more_pastes: Default::default(),
            frame: 0,
            finished: false,
            suggestible: false,
        }
    }
    pub fn set_session_notify_seconds(&mut self, seconds: Option<i64>) {
        self.session_notify_after = seconds
            .filter(|&seconds| seconds > 0)
            .map(|seconds| Duration::from_secs(seconds as u64));
    }

    pub fn streaming_turn(&self) -> Option<StreamingTurn> {
        let Phase::Streaming(submission) = self.phase else {
            return None;
        };
        Some(StreamingTurn {
            session_id: self.start.session_id.clone(),
            submission,
        })
    }

    pub fn busy(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }
    pub fn theme(&self) -> ThemeKind {
        self.start.theme.unwrap_or(ThemeKind::Dark)
    }
    pub fn target(&self) -> Target {
        self.panels
            .keys()
            .next()
            .copied()
            .into_iter()
            .chain(self.ui.target())
            .min()
            .unwrap_or(Target::Chat)
    }
    pub(crate) fn next_id(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }
    pub(crate) fn view(&self) -> StreamView {
        StreamView {
            width: self.width,
            height: self.height,
            theme: self.theme(),
            show_reasoning: self.show_reasoning,
        }
    }
    pub(crate) fn welcome(&self) -> bool {
        self.last.is_none()
            && self.stream.stats.turns == 0
            && !self
                .start
                .history
                .iter()
                .any(|m| matches!(m.role.as_str(), "user" | "assistant"))
    }
    pub(crate) fn scan(&mut self) -> Vec<Effect> {
        self.scan = self.next_id();
        vec![Effect::Scan(self.scan, self.start.cwd.clone())]
    }
}
