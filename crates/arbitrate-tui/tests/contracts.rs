//! Acceptance tests for Task 2 cross-layer port traits, M4 placeholder slots,
//! and minimal Elm `update -> Effect -> Msg -> render` loop on `TestBackend`.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use arbitrate_agent::Event;
use arbitrate_agent::agent::SummaryError;
use arbitrate_agent::goal::{TurnResult, Verdict};
use arbitrate_core::types::{FilePart, ImagePart, Message, Usage};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use arbitrate_tui::elm::{AppModel, CoreEffect, CoreMsg};
use arbitrate_tui::ports::{
    AgentHandle, AgentsPanelView, AgentsQuery, BoxFuture, CapturedOutput, CheckCacheEntry,
    CronBadgeProvider, GoalPanelProvider, M4Slots, PredictionToken, ReleaseInfo, SessionNotifier,
    SubagentNoticePreview, SubagentPanelProvider, SubcommandRunner, TuiOptions, UpgradeError,
    UpgradeOutcome, UpgradeRunOpts, UpgradeService, WorktreePanelProvider, WorktreeRow,
};
use arbitrate_tui::test_driver::TestHarness;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use tokio::sync::{mpsc, watch};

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
    fn set_active(&self, _: bool) {}
    fn set_goal(&self, _: String, _: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn judge(
        &self,
        _: String,
        _: TurnResult,
        _: CancelSignal,
    ) -> BoxFuture<'_, Result<Verdict, String>> {
        Box::pin(async { Ok(Verdict::default()) })
    }
}

struct StubSubagents;
impl SubagentPanelProvider for StubSubagents {
    fn badge_counts(&self) -> (usize, usize) {
        (2, 1)
    }
    fn latest_pending_notice(&self) -> Option<SubagentNoticePreview> {
        Some(SubagentNoticePreview {
            sub_sid: "20261224-000000-0123456789abcdef".into(),
            status: "completed".into(),
            description: "audit".into(),
        })
    }
    fn query_panel(
        &self,
        query: AgentsQuery,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<AgentsPanelView, String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            match query {
                AgentsQuery::Types => Ok(AgentsPanelView::Types { rows: vec![] }),
                AgentsQuery::Session | AgentsQuery::All => Ok(AgentsPanelView::Rows {
                    show_all: matches!(query, AgentsQuery::All),
                    current_sid: "20261224-000000-fedcba9876543210".into(),
                    rows: vec![],
                    project_total: 0,
                    custom_types_count: 0,
                }),
            }
        })
    }
}

struct StubWorktrees;
impl WorktreePanelProvider for StubWorktrees {
    fn active_count(&self) -> usize {
        1
    }
    fn list(&self, cancel: CancelSignal) -> BoxFuture<'_, Result<Vec<WorktreeRow>, String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            Ok(vec![WorktreeRow {
                id: "worktree-1".into(),
                branch: "feature".into(),
                path: "/project/worktrees/worktree-1".into(),
            }])
        })
    }
}

struct StubCron;
impl CronBadgeProvider for StubCron {
    fn badge_text(&self) -> Option<String> {
        Some("CRON".into())
    }

    fn refresh(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct RefreshingCron {
    reads: AtomicUsize,
    sampled: watch::Sender<Option<usize>>,
}

impl CronBadgeProvider for RefreshingCron {
    fn badge_text(&self) -> Option<String> {
        let count = self.reads.load(Ordering::Relaxed).min(2);
        self.sampled.send_replace(Some(count));
        (count > 0).then(|| format!("cron {count}"))
    }

    fn refresh(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            self.reads.fetch_add(1, Ordering::Relaxed);
        })
    }
}

async fn drive_with_cron(
    no_save: bool,
    cron: Arc<RefreshingCron>,
    cancel: CancelSignal,
) -> Option<String> {
    use arbitrate_tui::{
        loop_driver::{LoopChannels, TurnCancelSlot},
        model::{Model, Startup},
        run::{Runtime, drive},
        terminal::InlineTerminal,
    };
    use ratatui::backend::TestBackend;

    let mut options = TuiOptions::new(Arc::new(MemoryAgentHandle::new()));
    options.no_save = no_save;
    options.m4_slots.cron = Some(cron);
    let runtime = Runtime::new(
        options,
        Arc::new(WorktreeHost),
        TurnCancelSlot::new(cancel.clone()),
    );
    let mut terminal = InlineTerminal::from_backend(TestBackend::new(120, 24), 1).unwrap();
    let mut model = Model::new(Startup::default());
    drive(
        &mut terminal,
        &mut model,
        runtime,
        LoopChannels::minimal(cancel),
        &mut Vec::new(),
    )
    .await
    .unwrap();
    model.start.status.cron
}

#[tokio::test]
async fn saved_tui_refreshes_cron_on_start_and_later_without_reading_in_no_save() {
    let (sampled, mut observations) = watch::channel(None);
    let saved = Arc::new(RefreshingCron {
        reads: AtomicUsize::new(0),
        sampled,
    });
    let no_save = Arc::new(RefreshingCron {
        reads: AtomicUsize::new(0),
        sampled: watch::channel(None).0,
    });
    let (stop, signal) = CancelSource::new();
    let observe = async {
        drop(
            observations
                .wait_for(|&count| count == Some(1))
                .await
                .unwrap(),
        );
        drop(
            observations
                .wait_for(|&count| count == Some(2))
                .await
                .unwrap(),
        );
        stop.cancel();
    };
    let (saved_badge, no_save_badge, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            drive_with_cron(false, saved, signal.clone()),
            drive_with_cron(true, no_save.clone(), signal),
            observe,
        )
    })
    .await
    .expect("saved TUI should sample the badge both at startup and after the next refresh");
    assert_eq!(saved_badge.as_deref(), Some("cron 2"));
    assert_eq!(no_save_badge, None);
    assert_eq!(no_save.reads.load(Ordering::Relaxed), 0);
    assert!(no_save.sampled.borrow().is_none());
}

struct StubNotifier;
impl SessionNotifier for StubNotifier {
    fn notify_turn_complete(
        &self,
        session_id: String,
        notification: arbitrate_agent::Notification,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            if session_id.is_empty() || notification.body.is_empty() || cancel.is_cancelled() {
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

    // M4 ports via dyn.
    let goal = opts.m4_slots.goal.as_ref().unwrap();
    goal.set_active(true);
    goal.set_goal("session".into(), "fixture goal".into())
        .await
        .unwrap();
    let subagents = opts.m4_slots.subagents.as_ref().unwrap();
    assert_eq!(subagents.badge_counts(), (2, 1));
    assert_eq!(
        subagents.latest_pending_notice().unwrap().status,
        "completed"
    );
    let (sub_cancel, sub_signal) = CancelSource::new();
    assert!(matches!(
        subagents
            .query_panel(AgentsQuery::All, sub_signal.clone())
            .await
            .unwrap(),
        AgentsPanelView::Rows { show_all: true, .. }
    ));
    sub_cancel.cancel();
    assert!(
        subagents
            .query_panel(AgentsQuery::Session, sub_signal)
            .await
            .is_err()
    );
    let worktrees = opts.m4_slots.worktrees.as_ref().unwrap();
    assert_eq!(worktrees.active_count(), 1);
    let (cancel, signal) = CancelSource::new();
    assert_eq!(
        worktrees.list(signal.clone()).await.unwrap()[0].id,
        "worktree-1"
    );
    cancel.cancel();
    assert!(worktrees.list(signal).await.is_err());
    let cron = opts.m4_slots.cron.as_ref().unwrap();
    cron.refresh().await;
    assert_eq!(cron.badge_text().as_deref(), Some("CRON"));
    let (_source, signal) = CancelSource::new();
    opts.m4_slots
        .notifier
        .as_ref()
        .unwrap()
        .notify_turn_complete(
            "s1".into(),
            arbitrate_agent::Notification {
                event: "session.completed".into(),
                title: "fixture".into(),
                body: "done".into(),
            },
            signal,
        )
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

struct WorktreeHost;
impl arbitrate_tui::ports::Host for WorktreeHost {}

enum PanelFixture {
    Empty,
    Populated,
    GitError,
    Slow(Arc<std::sync::atomic::AtomicBool>),
}

impl WorktreePanelProvider for PanelFixture {
    fn active_count(&self) -> usize {
        panic!("the disk panel must use async list, not the active snapshot");
    }

    fn list(&self, cancel: CancelSignal) -> BoxFuture<'_, Result<Vec<WorktreeRow>, String>> {
        Box::pin(async move {
            match self {
                Self::Empty => Ok(vec![]),
                Self::Populated => Ok(vec![
                    WorktreeRow {
                        id: "20260101-010101-111111".into(),
                        branch: "old".into(),
                        path: "/path with spaces/older".into(),
                    },
                    WorktreeRow {
                        id: "20260102-010101-222222".into(),
                        branch: "abcdefghijklmnopqrstuvwxyz0123456789".into(),
                        path: "/path/newer".into(),
                    },
                ]),
                Self::GitError => Err("git fixture failed".into()),
                Self::Slow(observed) => {
                    cancel.cancelled().await;
                    observed.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(vec![])
                }
            }
        })
    }
}

async fn worktrees_scrollback(provider: Option<PanelFixture>) -> String {
    use arbitrate_tui::{
        loop_driver::{LoopChannels, TurnCancelSlot},
        model::Startup,
        run::Runtime,
        test_driver::run_script,
    };
    let (_source, signal) = CancelSource::new();
    let mut options = TuiOptions::new(Arc::new(MemoryAgentHandle::new()));
    options.m4_slots.worktrees =
        provider.map(|fixture| Arc::new(fixture) as Arc<dyn WorktreePanelProvider>);
    let runtime = Runtime::new(
        options,
        Arc::new(WorktreeHost),
        TurnCancelSlot::new(signal.clone()),
    );
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    run_script(
        Startup {
            interactive: true,
            ..Startup::default()
        },
        runtime,
        LoopChannels::minimal(signal),
        ["@scrollback", "/worktrees ignored", "/exit"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        &mut stdout,
        &mut stderr,
    )
    .await
    .unwrap();
    assert!(stderr.is_empty(), "{stderr:?}");
    String::from_utf8(stdout).unwrap()
}

#[tokio::test]
async fn worktrees_renders_provider_states_in_scrollback() {
    let unavailable = worktrees_scrollback(None).await;
    assert!(
        unavailable.contains("/worktrees: unavailable"),
        "{unavailable}"
    );
    let empty = worktrees_scrollback(Some(PanelFixture::Empty)).await;
    assert!(empty.contains("no arbitrate-managed worktrees"), "{empty}");
    let error = worktrees_scrollback(Some(PanelFixture::GitError)).await;
    assert!(error.contains("/worktrees: git fixture failed"), "{error}");
    let table = worktrees_scrollback(Some(PanelFixture::Populated)).await;
    let newer = table
        .find("20260102-010101-222222 abcdefghijklmnopqrstuvwxyz012…")
        .unwrap();
    let older = table.find("/path with spaces/older").unwrap();
    assert!(
        newer < older
            && table.contains("WT-ID")
            && table.contains("BRANCH")
            && table.contains("PATH"),
        "{table}"
    );
    assert!(table.contains("/path/newer"), "{table}");
    assert!(
        table.contains("git -C <path> status") && table.contains("arbitrate worktree gc"),
        "{table}"
    );
}

#[tokio::test]
async fn worktrees_timeout_cancels_provider_before_reporting() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let observed = Arc::new(AtomicBool::new(false));
    let screen = worktrees_scrollback(Some(PanelFixture::Slow(observed.clone()))).await;
    assert!(observed.load(Ordering::SeqCst));
    assert!(screen.contains("/worktrees: timed out"), "{screen}");
    assert!(
        !screen.contains("no arbitrate-managed worktrees"),
        "{screen}"
    );
}
