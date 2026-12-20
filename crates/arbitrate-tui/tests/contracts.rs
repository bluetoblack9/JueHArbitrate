//! Acceptance tests for Task 2 cross-layer port traits, M4 placeholder slots,
//! and minimal Elm `update -> Effect -> Msg -> render` loop on `TestBackend`.

use std::sync::{Arc, Mutex};

use arbitrate_agent::Event;
use arbitrate_agent::agent::SummaryError;
use arbitrate_core::types::{FilePart, ImagePart, Message, Usage};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use arbitrate_tui::elm::{AppModel, CoreEffect, CoreMsg};
use arbitrate_tui::ports::{
    AgentHandle, BoxFuture, CapturedOutput, CheckCacheEntry, CronBadgeProvider, GoalPanelProvider,
    M4Slots, PredictionToken, ReleaseInfo, SessionNotifier, SubagentPanelProvider,
    SubcommandRunner, TuiOptions, UpgradeError, UpgradeOutcome, UpgradeRunOpts, UpgradeService,
    WorktreePanelProvider,
};
use arbitrate_tui::test_driver::TestHarness;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use tokio::sync::mpsc;

struct MemoryUpgradeService {
    cache: Mutex<Option<CheckCacheEntry>>,
}

impl UpgradeService for MemoryUpgradeService {
    fn channel_configured(&self) -> bool {
        true
    }

    fn is_dev_build(&self) -> bool {
        false
    }

    fn check(
        &self,
        _cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<Option<ReleaseInfo>, UpgradeError>> {
        Box::pin(async {
            Ok(Some(ReleaseInfo {
                tag: "v0.2.0".into(),
                version: "0.2.0".into(),
                notes: "release notes".into(),
            }))
        })
    }

    fn run(
        &self,
        opts: UpgradeRunOpts,
        _cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<UpgradeOutcome, UpgradeError>> {
        Box::pin(async move {
            if opts.dry_run {
                Ok(UpgradeOutcome::DryRunVerified {
                    from: "0.1.0".into(),
                    to: "0.2.0".into(),
                })
            } else {
                Ok(UpgradeOutcome::Upgraded {
                    from: "0.1.0".into(),
                    to: "0.2.0".into(),
                })
            }
        })
    }

    fn load_check_cache(&self) -> Option<CheckCacheEntry> {
        self.cache.lock().unwrap().clone()
    }

    fn save_check_cache(&self, entry: &CheckCacheEntry) -> Result<(), String> {
        *self.cache.lock().unwrap() = Some(entry.clone());
        Ok(())
    }
}

struct MemoryAgentHandle {
    model: Mutex<String>,
    effort: Mutex<String>,
    mode: Mutex<String>,
    messages: Mutex<Vec<Message>>,
    predictions: Mutex<Vec<(PredictionToken, String)>>,
}

impl MemoryAgentHandle {
    fn new() -> Self {
        Self {
            model: Mutex::new("deepseek-chat".into()),
            effort: Mutex::new("high".into()),
            mode: Mutex::new("normal".into()),
            messages: Mutex::new(Vec::new()),
            predictions: Mutex::new(Vec::new()),
        }
    }
}

impl AgentHandle for MemoryAgentHandle {
    fn prompt(&self, text: &str, _cancel: CancelSignal) -> Result<mpsc::Receiver<Event>, String> {
        let (tx, rx) = mpsc::channel(4);
        let text = text.to_owned();
        tokio::spawn(async move {
            let _ = tx
                .send(Event::MessageDelta {
                    delta: format!("reply:{text}"),
                    reasoning: false,
                })
                .await;
            let _ = tx
                .send(Event::AgentEnd {
                    turns: 1,
                    usage: Usage::default(),
                    tool_calls: 0,
                })
                .await;
        });
        Ok(rx)
    }

    fn prompt_files(
        &self,
        text: &str,
        _images: Vec<ImagePart>,
        _files: Vec<FilePart>,
        cancel: CancelSignal,
    ) -> Result<mpsc::Receiver<Event>, String> {
        self.prompt(text, cancel)
    }

    fn messages(&self) -> Vec<Message> {
        self.messages.lock().unwrap().clone()
    }

    fn reset(&self, history: Vec<Message>) -> Result<(), String> {
        *self.messages.lock().unwrap() = history;
        Ok(())
    }

    fn summarise(
        &self,
        _cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<(String, Usage), SummaryError>> {
        Box::pin(async { Ok(("summary".into(), Usage::default())) })
    }

    fn set_model(&self, model: &str) -> Result<(), String> {
        *self.model.lock().unwrap() = model.into();
        Ok(())
    }

    fn set_effort(&self, effort: &str) -> Result<(), String> {
        *self.effort.lock().unwrap() = effort.into();
        Ok(())
    }

    fn set_mode_label(&self, label: &str) -> Result<(), String> {
        *self.mode.lock().unwrap() = label.into();
        Ok(())
    }

    fn attach_predicted_next(&self, text: &str) -> Result<(), String> {
        if let Some(last) = self.messages.lock().unwrap().last_mut() {
            last.predicted_next = text.into();
        }
        Ok(())
    }

    fn record_prediction(
        &self,
        token: PredictionToken,
        prediction: String,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<bool, String>> {
        Box::pin(async move {
            if cancel.is_cancelled() || prediction.is_empty() {
                return Ok(false);
            }
            self.predictions.lock().unwrap().push((token, prediction));
            Ok(true)
        })
    }

    fn cancel(&self) {}

    fn wait_idle(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct MemorySubcommandRunner;

impl SubcommandRunner for MemorySubcommandRunner {
    fn run_captured<'a>(
        &'a self,
        verb: &'a str,
        args: &'a [String],
    ) -> BoxFuture<'a, CapturedOutput> {
        Box::pin(async move {
            CapturedOutput {
                stdout: format!("{verb}:{}", args.join(" ")),
                stderr: String::new(),
                error: None,
            }
        })
    }
}

struct StubGoal;
impl GoalPanelProvider for StubGoal {
    fn status_badge(&self) -> Option<String> {
        Some("GOAL".into())
    }
    fn render_summary(&self) -> String {
        "active goal".into()
    }
}

struct StubSubagents;
impl SubagentPanelProvider for StubSubagents {
    fn active_count(&self) -> usize {
        2
    }
    fn render_panel(&self, include_all: bool) -> String {
        format!("agents(all={include_all})")
    }
}

struct StubWorktrees;
impl WorktreePanelProvider for StubWorktrees {
    fn active_count(&self) -> usize {
        1
    }
    fn render_panel(&self) -> String {
        "worktree-1".into()
    }
}

struct StubCron;
impl CronBadgeProvider for StubCron {
    fn badge_text(&self) -> Option<String> {
        Some("CRON".into())
    }
}

struct StubNotifier;
impl SessionNotifier for StubNotifier {
    fn notify_turn_complete<'a>(
        &'a self,
        session_id: &'a str,
        summary: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if session_id.is_empty() || summary.is_empty() {
                Err("empty".into())
            } else {
                Ok(())
            }
        })
    }
}

// Minimal Elm model driving update -> Effect -> Msg -> render on TestHarness.
struct MiniElmApp {
    trace: Vec<String>,
    status: String,
}

impl AppModel for MiniElmApp {
    type Msg = CoreMsg;
    type Effect = CoreEffect;

    fn update(&mut self, msg: CoreMsg) -> Vec<CoreEffect> {
        match msg {
            CoreMsg::Key(k) if k.code == KeyCode::Enter => {
                self.trace.push("key:enter".into());
                vec![
                    CoreEffect::CommitScrollback(vec![Line::from("committed: hello world")]),
                    CoreEffect::RunBlocking {
                        tag: "job",
                        work: Box::new(|| "done-42".into()),
                    },
                ]
            }
            CoreMsg::EffectCompleted { tag, payload } => {
                self.trace.push(format!("effect:{tag}:{payload}"));
                self.status = format!("{tag}={payload}");
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn desired_height(&self, _width: u16, max_height: u16) -> u16 {
        2.min(max_height)
    }

    fn render(&self, frame: &mut Frame<'_>) {
        let lines = vec![
            Line::from(format!("status: {}", self.status)),
            Line::from(format!("events: {}", self.trace.len())),
        ];
        frame.render_widget(Paragraph::new(lines), frame.area());
    }
}

#[tokio::test]
async fn ports_m4_slots_default_none_and_traits_are_object_safe() {
    // 1. Default M4Slots has all slots None.
    let empty_slots = M4Slots::default();
    assert!(empty_slots.is_empty());
    assert!(empty_slots.goal.is_none());
    assert!(empty_slots.subagents.is_none());
    assert!(empty_slots.worktrees.is_none());
    assert!(empty_slots.cron.is_none());
    assert!(empty_slots.notifier.is_none());

    // 2. Wire all cross-layer port traits through `dyn` doubles inside TuiOptions.
    let agent: Arc<dyn AgentHandle> = Arc::new(MemoryAgentHandle::new());
    let upgrade: Arc<dyn UpgradeService> = Arc::new(MemoryUpgradeService {
        cache: Mutex::new(None),
    });
    let subcommands: Arc<dyn SubcommandRunner> = Arc::new(MemorySubcommandRunner);

    let mut opts = TuiOptions::new(Arc::clone(&agent));
    assert!(opts.m4_slots.is_empty());
    opts.upgrade = Some(Arc::clone(&upgrade));
    opts.subcommands = Some(Arc::clone(&subcommands));
    opts.m4_slots = M4Slots {
        goal: Some(Arc::new(StubGoal)),
        subagents: Some(Arc::new(StubSubagents)),
        worktrees: Some(Arc::new(StubWorktrees)),
        cron: Some(Arc::new(StubCron)),
        notifier: Some(Arc::new(StubNotifier)),
    };
    assert!(!opts.m4_slots.is_empty());

    let (_src, cancel) = CancelSource::new();
    let up = opts.upgrade.as_ref().unwrap();
    assert!(up.channel_configured());
    assert!(!up.is_dev_build());
    let rel = up.check(cancel.clone()).await.unwrap().unwrap();
    assert_eq!(rel.tag, "v0.2.0");
    let outcome = up
        .run(
            UpgradeRunOpts {
                allow_dev: false,
                dry_run: true,
            },
            cancel.clone(),
        )
        .await
        .unwrap();
    assert!(matches!(outcome, UpgradeOutcome::DryRunVerified { .. }));
    let cache_entry = CheckCacheEntry {
        schema_version: 1,
        channel_owner: "owner".into(),
        channel_repo: "repo".into(),
        checked_at: 123,
        latest_tag: "v0.2.0".into(),
    };
    up.save_check_cache(&cache_entry).unwrap();
    assert_eq!(up.load_check_cache(), Some(cache_entry));

    // AgentHandle via dyn trait.
    let mut rx = opts.agent.prompt("hi", cancel.clone()).await_or_err();
    let first = rx.recv().await.unwrap();
    assert!(matches!(first, Event::MessageDelta { delta, .. } if delta == "reply:hi"));
    opts.agent.set_model("deepseek-reasoner").unwrap();
    opts.agent.set_effort("max").unwrap();
    opts.agent.set_mode_label("plan").unwrap();
    let recorded = opts
        .agent
        .record_prediction(
            PredictionToken {
                session_id: "s1".into(),
                turn_version: 1,
            },
            "next step".into(),
            cancel.clone(),
        )
        .await
        .unwrap();
    assert!(recorded);
    opts.agent.wait_idle().await;

    // SubcommandRunner via dyn trait.
    let cap = opts
        .subcommands
        .as_ref()
        .unwrap()
        .run_captured("skill", &["list".into(), "--json".into()])
        .await;
    assert_eq!(cap.stdout, "skill:list --json");
    assert!(cap.error.is_none());

    // M4 placeholder traits via dyn.
    assert_eq!(
        opts.m4_slots
            .goal
            .as_ref()
            .unwrap()
            .status_badge()
            .as_deref(),
        Some("GOAL")
    );
    assert_eq!(opts.m4_slots.subagents.as_ref().unwrap().active_count(), 2);
    assert_eq!(opts.m4_slots.worktrees.as_ref().unwrap().active_count(), 1);
    assert_eq!(
        opts.m4_slots.cron.as_ref().unwrap().badge_text().as_deref(),
        Some("CRON")
    );
    opts.m4_slots
        .notifier
        .as_ref()
        .unwrap()
        .notify_turn_complete("s1", "done")
        .await
        .unwrap();

    // 3. Minimal Elm AppModel: update -> Effect -> Msg -> render + backend scrollback verification.
    let mut harness = TestHarness::new(
        60,
        10,
        2,
        MiniElmApp {
            trace: Vec::new(),
            status: "idle".into(),
        },
    );
    harness.render();
    let effects = harness.send(CoreMsg::Key(KeyEvent::from(KeyCode::Enter)));
    let mut followups = Vec::new();
    for effect in effects {
        match effect {
            CoreEffect::CommitScrollback(lines) => harness.commit_scrollback(lines),
            CoreEffect::RunBlocking { tag, work } => {
                followups.push(CoreMsg::EffectCompleted {
                    tag,
                    payload: work(),
                });
            }
            _ => {}
        }
    }
    for msg in followups {
        let _ = harness.send(msg);
    }
    harness.render();
    harness.assert_no_line_overflow();

    assert_eq!(
        harness.model().trace,
        vec!["key:enter".to_owned(), "effect:job:done-42".to_owned()]
    );
    assert!(harness.render_to_string().contains("status: job=done-42"));
    assert_eq!(
        harness.committed_lines_text(),
        vec!["committed: hello world"]
    );
    assert!(
        harness
            .full_backend_text()
            .contains("committed: hello world"),
        "commit_scrollback must actually draw into TestBackend"
    );
}

trait UnwrapPrompt {
    fn await_or_err(self) -> mpsc::Receiver<Event>;
}
impl UnwrapPrompt for Result<mpsc::Receiver<Event>, String> {
    fn await_or_err(self) -> mpsc::Receiver<Event> {
        self.expect("prompt must succeed")
    }
}

#[test]
fn inherited_history_does_not_inflate_explicit_session_counts() {
    use arbitrate_tui::model::{Model, Startup};
    let history = vec![arbitrate_core::types::Message {
        role: "assistant".into(),
        tool_calls: vec![Default::default()],
        ..Default::default()
    }];
    let mut start = Startup {
        history,
        ..Default::default()
    };
    let memory = Model::new(start.clone());
    assert_eq!(
        (memory.stream.stats.turns, memory.stream.stats.tool_calls),
        (1, 1)
    );
    start.counts = Some((0, 0));
    let branch = Model::new(start);
    assert_eq!(
        (branch.stream.stats.turns, branch.stream.stats.tool_calls),
        (0, 0)
    );
    assert!(!branch.start.resumed);
}
