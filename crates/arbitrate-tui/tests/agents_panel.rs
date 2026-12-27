//! Integration tests for M4 Plan 3 T6: `/agents` panel & types rendering,
//! status bar subagent badges & narrow clipping, and `M4Wake` wake/dedup.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arbitrate_agent::Event;
use arbitrate_agent::agent::SummaryError;
use arbitrate_core::types::{FilePart, ImagePart, Message, Usage};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use arbitrate_tui::agent_stream::Stream;
use arbitrate_tui::elm::{CoreMsg, M4WakeEvent};
use arbitrate_tui::loop_driver::{LoopChannels, TerminalInput, TurnCancelSlot};
use arbitrate_tui::markdown::ThemeKind;
use arbitrate_tui::model::{Model, Startup};
use arbitrate_tui::msg::Effect;
use arbitrate_tui::ports::{
    AgentHandle, AgentTypeRow, AgentsPanelView, AgentsQuery, BoxFuture, CommandRequest,
    CommandResult, Host, SubagentNoticePreview, SubagentPanelProvider, SubagentRow, TuiOptions,
};
use arbitrate_tui::render::Block;
use arbitrate_tui::run::{Runtime, drive};
use arbitrate_tui::statusbar::Status;
use arbitrate_tui::styles::Palette;
use arbitrate_tui::terminal::InlineTerminal;
use arbitrate_tui::test_driver::{TestHarness, buffer_to_lines};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use tokio::sync::{Notify, mpsc};

// ---------------------------------------------------------------------------
// Shared in-memory doubles & TestBackend helpers
// ---------------------------------------------------------------------------

struct DummyAgent;

impl AgentHandle for DummyAgent {
    fn prompt(&self, _text: &str, _cancel: CancelSignal) -> Result<mpsc::Receiver<Event>, String> {
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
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
        Vec::new()
    }

    fn reset(&self, _history: Vec<Message>) -> Result<(), String> {
        Ok(())
    }

    fn summarise(
        &self,
        _cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<(String, Usage), SummaryError>> {
        Box::pin(async { Ok((String::new(), Usage::default())) })
    }

    fn set_model(&self, _model: &str) -> Result<(), String> {
        Ok(())
    }

    fn set_effort(&self, _effort: &str) -> Result<(), String> {
        Ok(())
    }

    fn set_mode_label(&self, _label: &str) -> Result<(), String> {
        Ok(())
    }

    fn attach_predicted_next(&self, _text: &str) -> Result<(), String> {
        Ok(())
    }

    fn record_prediction(
        &self,
        _token: arbitrate_tui::ports::PredictionToken,
        _prediction: String,
        _cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<bool, String>> {
        Box::pin(async { Ok(false) })
    }

    fn cancel(&self) {}

    fn wait_idle(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct SessionSwitchHost {
    next_sid: Mutex<String>,
    switches: AtomicUsize,
}

impl SessionSwitchHost {
    fn new(sid: &str) -> Self {
        Self {
            next_sid: Mutex::new(sid.to_owned()),
            switches: AtomicUsize::new(0),
        }
    }

    fn set_next_sid(&self, sid: &str) {
        *self.next_sid.lock().unwrap() = sid.to_owned();
    }

    fn switch_count(&self) -> usize {
        self.switches.load(Ordering::SeqCst)
    }
}

impl Host for SessionSwitchHost {
    fn command(
        &self,
        request: CommandRequest,
        _cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<CommandResult, String>> {
        let sid = self.next_sid.lock().unwrap().clone();
        Box::pin(async move {
            match request {
                CommandRequest::Session("/branch" | "/compact" | "/clear") => {
                    self.switches.fetch_add(1, Ordering::SeqCst);
                    Ok(CommandResult::Switch(
                        Box::new(Startup {
                            interactive: true,
                            session_id: sid,
                            ..Default::default()
                        }),
                        Vec::new(),
                    ))
                }
                other => Err(format!("unexpected host command: {other:?}")),
            }
        })
    }
}

struct NoopHost;
impl Host for NoopHost {}

#[derive(Clone)]
struct ScriptedSubagents {
    badges: Arc<Mutex<(usize, usize)>>,
    notice: Arc<Mutex<Option<SubagentNoticePreview>>>,
    peek_calls: Arc<AtomicUsize>,
    handler: Arc<dyn Fn(AgentsQuery) -> Result<AgentsPanelView, String> + Send + Sync>,
}

impl ScriptedSubagents {
    fn new(
        handler: impl Fn(AgentsQuery) -> Result<AgentsPanelView, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            badges: Arc::new(Mutex::new((0, 0))),
            notice: Arc::new(Mutex::new(None)),
            peek_calls: Arc::new(AtomicUsize::new(0)),
            handler: Arc::new(handler),
        }
    }

    fn with_state(badges: (usize, usize), notice: Option<SubagentNoticePreview>) -> Self {
        Self {
            badges: Arc::new(Mutex::new(badges)),
            notice: Arc::new(Mutex::new(notice)),
            peek_calls: Arc::new(AtomicUsize::new(0)),
            handler: Arc::new(|_| {
                Ok(AgentsPanelView::Unavailable {
                    message: "unused".into(),
                })
            }),
        }
    }

    fn set_badges(&self, active: usize, bg_done: usize) {
        *self.badges.lock().unwrap() = (active, bg_done);
    }

    fn set_notice(&self, notice: Option<SubagentNoticePreview>) {
        *self.notice.lock().unwrap() = notice;
    }
}

impl SubagentPanelProvider for ScriptedSubagents {
    fn badge_counts(&self) -> (usize, usize) {
        *self.badges.lock().unwrap()
    }

    fn latest_pending_notice(&self) -> Option<SubagentNoticePreview> {
        self.peek_calls.fetch_add(1, Ordering::SeqCst);
        self.notice.lock().unwrap().clone()
    }

    fn query_panel(
        &self,
        query: AgentsQuery,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<AgentsPanelView, String>> {
        let result = if cancel.is_cancelled() {
            Err("cancelled".into())
        } else {
            (self.handler)(query)
        };
        Box::pin(async move { result })
    }
}

#[derive(Clone, Debug)]
struct StyledRow {
    text: String,
    fg: Color,
}

fn buffer_styled_rows(buf: &Buffer) -> Vec<StyledRow> {
    let text_rows = buffer_to_lines(buf);
    text_rows
        .into_iter()
        .enumerate()
        .map(|(y, raw)| {
            let trimmed = raw.trim_end().to_owned();
            let mut fg = Color::Reset;
            for x in 0..buf.area.width {
                let cell = &buf[(x + buf.area.x, y as u16 + buf.area.y)];
                if !cell.symbol().trim().is_empty() || x == 0 {
                    fg = cell.fg;
                    if !cell.symbol().trim().is_empty() {
                        break;
                    }
                }
            }
            StyledRow { text: trimmed, fg }
        })
        .collect()
}

fn all_styled_rows(backend: &TestBackend) -> Vec<StyledRow> {
    let mut rows = buffer_styled_rows(backend.scrollback());
    rows.extend(buffer_styled_rows(backend.buffer()));
    rows.into_iter().filter(|r| !r.text.is_empty()).collect()
}

async fn run_panel_commands(
    provider: Option<Arc<dyn SubagentPanelProvider>>,
    no_save: bool,
    width: u16,
    commands: &[(&str, &str)],
) -> Vec<StyledRow> {
    let (tx, inputs) = mpsc::channel(32);
    let (_cancel, signal) = CancelSource::new();
    let mut channels = LoopChannels::minimal(signal.clone());
    channels.terminal_rx = Some(inputs);
    channels.status_bar_period = Duration::from_secs(3600);

    let mut opts = TuiOptions::new(Arc::new(DummyAgent));
    opts.no_save = no_save;
    opts.m4_slots.subagents = provider;

    let runtime = Runtime::new(opts, Arc::new(NoopHost), TurnCancelSlot::new(signal));
    let mut terminal =
        InlineTerminal::from_backend(TestBackend::new(width, 40), 1).expect("TestBackend");
    let backend = terminal.shared_backend().clone();
    let mut model = Model::new(Startup {
        interactive: true,
        theme: Some(ThemeKind::Dark),
        ..Default::default()
    });
    let mut out = Vec::new();

    let drive_task = tokio::spawn(async move {
        drive(&mut terminal, &mut model, runtime, channels, &mut out)
            .await
            .unwrap();
    });

    for &(line, wait_for) in commands {
        let prev_matches = backend.with(|b| {
            all_styled_rows(b)
                .into_iter()
                .filter(|r| r.text.contains(wait_for))
                .count()
        });
        if !line.is_empty() {
            tx.send(TerminalInput::Paste(line.to_owned()))
                .await
                .unwrap();
        }
        tx.send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let count = backend.with(|b| {
                    all_styled_rows(b)
                        .into_iter()
                        .filter(|r| r.text.contains(wait_for))
                        .count()
                });
                if count > prev_matches {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {wait_for:?} after {line:?}"));
    }
    tx.send(TerminalInput::Paste("/exit".into())).await.unwrap();
    tx.send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
        .await
        .unwrap();
    drop(tx);
    drive_task.await.unwrap();

    backend.with(all_styled_rows)
}

fn find_row<'a>(rows: &'a [StyledRow], needle: &str) -> &'a StyledRow {
    rows.iter()
        .find(|r| r.text.contains(needle))
        .unwrap_or_else(|| {
            let dump: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
            panic!("missing row containing {needle:?} in:\n{}", dump.join("\n"));
        })
}

fn dark_palette() -> Palette {
    Palette::for_theme(ThemeKind::Dark)
}

// ---------------------------------------------------------------------------
// 1. `/agents` unavailable (`m4_slots.subagents == None`), unknown arg, & cancel
// ---------------------------------------------------------------------------

#[tokio::test]
async fn agents_unavailable_when_slot_is_none_and_unknown_arg_returns_error() {
    let palette = dark_palette();
    let notice_fg = palette.muted.fg.unwrap();
    let error_fg = palette.error.fg.unwrap();

    let rows = run_panel_commands(
        None,
        true,
        140,
        &[
            ("/agents", "/agents: unavailable"),
            ("/agents --all", "/agents: unavailable"),
            ("/agents -a", "/agents: unavailable"),
            ("/agents types", "/agents types: unavailable"),
            ("/agents bogus", "/agents: unknown arg bogus"),
        ],
    )
    .await;

    let unavail_count = rows
        .iter()
        .filter(|r| {
            r.text == "/agents: unavailable (--no-save or session not initialised)"
                && r.fg == notice_fg
        })
        .count();
    assert_eq!(
        unavail_count, 3,
        "expected 3 /agents unavailable notices: {rows:?}"
    );

    let types_unavail = find_row(
        &rows,
        "/agents types: unavailable (--no-save or session not initialised)",
    );
    assert_eq!(
        types_unavail.text,
        "/agents types: unavailable (--no-save or session not initialised)"
    );
    assert_eq!(types_unavail.fg, notice_fg);

    let err_row = find_row(
        &rows,
        "/agents: unknown arg bogus (only --all / -a / types)",
    );
    assert_eq!(
        err_row.text,
        "/agents: unknown arg bogus (only --all / -a / types)"
    );
    assert_eq!(err_row.fg, error_fg);
}

#[tokio::test]
async fn agents_driver_cancels_in_flight_query_on_replacement_and_expire() {
    struct CancellableProvider {
        session_started: Arc<Notify>,
        session_cancelled: Arc<AtomicBool>,
        session_calls: Arc<AtomicUsize>,
    }

    impl SubagentPanelProvider for CancellableProvider {
        fn badge_counts(&self) -> (usize, usize) {
            (0, 0)
        }

        fn latest_pending_notice(&self) -> Option<SubagentNoticePreview> {
            None
        }

        fn query_panel(
            &self,
            query: AgentsQuery,
            cancel: CancelSignal,
        ) -> BoxFuture<'_, Result<AgentsPanelView, String>> {
            let started = self.session_started.clone();
            let cancelled = self.session_cancelled.clone();
            let calls = self.session_calls.clone();
            Box::pin(async move {
                match query {
                    AgentsQuery::Session => {
                        calls.fetch_add(1, Ordering::SeqCst);
                        started.notify_one();
                        cancel.cancelled().await;
                        cancelled.store(true, Ordering::SeqCst);
                        Err("cancelled".into())
                    }
                    AgentsQuery::All => Ok(AgentsPanelView::Rows {
                        show_all: true,
                        current_sid: "sid-1".into(),
                        rows: vec![],
                        project_total: 0,
                        custom_types_count: 0,
                    }),
                    AgentsQuery::Types => Ok(AgentsPanelView::Types { rows: vec![] }),
                }
            })
        }
    }

    // Subcase A: replacement (`/agents` followed by `/agents --all` while in-flight).
    {
        let session_started = Arc::new(Notify::new());
        let session_cancelled = Arc::new(AtomicBool::new(false));
        let provider = Arc::new(CancellableProvider {
            session_started: session_started.clone(),
            session_cancelled: session_cancelled.clone(),
            session_calls: Arc::new(AtomicUsize::new(0)),
        });

        let (tx, inputs) = mpsc::channel(8);
        let (_cancel_src, signal) = CancelSource::new();
        let mut channels = LoopChannels::minimal(signal.clone());
        channels.terminal_rx = Some(inputs);
        channels.status_bar_period = Duration::from_secs(3600);

        let mut opts = TuiOptions::new(Arc::new(DummyAgent));
        opts.m4_slots.subagents = Some(provider.clone());
        let runtime = Runtime::new(opts, Arc::new(NoopHost), TurnCancelSlot::new(signal));

        let mut terminal =
            InlineTerminal::from_backend(TestBackend::new(140, 30), 1).expect("TestBackend");
        let backend = terminal.shared_backend().clone();
        let mut model = Model::new(Startup {
            interactive: true,
            theme: Some(ThemeKind::Dark),
            ..Default::default()
        });
        let mut out = Vec::new();

        let drive_task = tokio::spawn(async move {
            drive(&mut terminal, &mut model, runtime, channels, &mut out)
                .await
                .unwrap();
        });

        tx.send(TerminalInput::Paste("/agents".into()))
            .await
            .unwrap();
        tx.send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
            .await
            .unwrap();
        session_started.notified().await;

        tx.send(TerminalInput::Paste("/agents --all".into()))
            .await
            .unwrap();
        tx.send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let rows = backend.with(all_styled_rows);
                if rows
                    .iter()
                    .any(|r| r.text.contains("no subagents in this project yet"))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("second query result should render");

        assert!(
            session_cancelled.load(Ordering::SeqCst),
            "replaced /agents query must be cancelled"
        );
        let rows = backend.with(all_styled_rows);
        assert!(
            rows.iter()
                .any(|r| r.text.contains("no subagents in this project yet")),
            "second query result should render: {rows:?}"
        );
        assert!(
            !rows.iter().any(|r| r.text.contains("/agents: cancelled")),
            "cancelled first query must not surface an error block: {rows:?}"
        );

        drop(tx);
        drive_task.await.unwrap();
    }

    // Subcase B: `expire_queries()` when a turn prompt is submitted cancels dangling Pending::Agents.
    {
        let session_started = Arc::new(Notify::new());
        let session_cancelled = Arc::new(AtomicBool::new(false));
        let provider = Arc::new(CancellableProvider {
            session_started: session_started.clone(),
            session_cancelled: session_cancelled.clone(),
            session_calls: Arc::new(AtomicUsize::new(0)),
        });

        let (tx, inputs) = mpsc::channel(8);
        let (_cancel_src, signal) = CancelSource::new();
        let mut channels = LoopChannels::minimal(signal.clone());
        channels.terminal_rx = Some(inputs);
        channels.status_bar_period = Duration::from_secs(3600);

        let mut opts = TuiOptions::new(Arc::new(DummyAgent));
        opts.m4_slots.subagents = Some(provider.clone());
        let runtime = Runtime::new(opts, Arc::new(NoopHost), TurnCancelSlot::new(signal));

        let mut terminal =
            InlineTerminal::from_backend(TestBackend::new(140, 30), 1).expect("TestBackend");
        let mut model = Model::new(Startup {
            interactive: true,
            theme: Some(ThemeKind::Dark),
            ..Default::default()
        });
        let mut out = Vec::new();

        let drive_task = tokio::spawn(async move {
            drive(&mut terminal, &mut model, runtime, channels, &mut out)
                .await
                .unwrap();
        });

        tx.send(TerminalInput::Paste("/agents".into()))
            .await
            .unwrap();
        tx.send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
            .await
            .unwrap();
        session_started.notified().await;

        tx.send(TerminalInput::Paste("hello".into())).await.unwrap();
        tx.send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
            .await
            .unwrap();

        tokio::time::timeout(Duration::from_secs(2), async {
            while !session_cancelled.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("expire_queries must cancel Pending::Agents when sending a prompt");

        drop(tx);
        drive_task.await.unwrap();
    }
}

// ---------------------------------------------------------------------------
// 2. `/agents` & `/agents types` panel rendering via `run_with`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn agents_panel_unavailable_and_error_omit_custom_types_hint() {
    let palette = dark_palette();
    let notice_fg = palette.muted.fg.unwrap();
    let error_fg = palette.error.fg.unwrap();

    let unavailable_provider = Arc::new(ScriptedSubagents::new(|_| {
        Ok(AgentsPanelView::Unavailable {
            message: "custom unavailable reason".into(),
        })
    }));
    let rows = run_panel_commands(
        Some(unavailable_provider),
        false,
        140,
        &[("/agents", "custom unavailable reason")],
    )
    .await;
    let row = find_row(&rows, "custom unavailable reason");
    assert_eq!(row.text, "custom unavailable reason");
    assert_eq!(row.fg, notice_fg);
    assert!(
        !rows
            .iter()
            .any(|r| r.text.contains("custom agent type(s) defined")),
        "Unavailable must not attach agentTypesHint: {rows:?}"
    );

    let err_provider = Arc::new(ScriptedSubagents::new(|_| Err("store read failed".into())));
    let rows = run_panel_commands(
        Some(err_provider),
        false,
        140,
        &[("/agents", "/agents: store read failed")],
    )
    .await;
    let row = find_row(&rows, "/agents: store read failed");
    assert_eq!(row.text, "/agents: store read failed");
    assert_eq!(row.fg, error_fg);
    assert!(
        !rows
            .iter()
            .any(|r| r.text.contains("custom agent type(s) defined")),
        "Err must not attach agentTypesHint: {rows:?}"
    );
}

#[tokio::test]
async fn agents_panel_empty_states_custom_hint_and_empty_current_sid_fallback() {
    let palette = dark_palette();
    let notice_fg = palette.muted.fg.unwrap();
    let output_fg = palette.text.fg.unwrap();

    // 1. Current session empty, project_total == 0, custom_types_count == 0
    let p1 = Arc::new(ScriptedSubagents::new(|_| {
        Ok(AgentsPanelView::Rows {
            show_all: false,
            current_sid: "20261224-000000-11112222".into(),
            rows: vec![],
            project_total: 0,
            custom_types_count: 0,
        })
    }));
    let rows = run_panel_commands(
        Some(p1),
        false,
        140,
        &[("/agents", "no subagents in this project yet")],
    )
    .await;
    let empty_project = find_row(&rows, "no subagents in this project yet");
    assert_eq!(
        empty_project.text,
        "no subagents in this project yet — the model spawns them via the `agent` tool"
    );
    assert_eq!(empty_project.fg, notice_fg);
    assert!(
        !rows
            .iter()
            .any(|r| r.text.contains("custom agent type(s) defined"))
    );

    // 2. Current session empty, project_total == 5, custom_types_count == 2 -> prompts --all + hint
    let p2 = Arc::new(ScriptedSubagents::new(|_| {
        Ok(AgentsPanelView::Rows {
            show_all: false,
            current_sid: "20261224-000000-11112222".into(),
            rows: vec![],
            project_total: 5,
            custom_types_count: 2,
        })
    }));
    let rows = run_panel_commands(
        Some(p2),
        false,
        140,
        &[("/agents", "no subagents in this session yet")],
    )
    .await;
    let empty_session = find_row(&rows, "no subagents in this session yet");
    assert_eq!(
        empty_session.text,
        "no subagents in this session yet — pass `--all` to see 5 from prior sessions in this project"
    );
    assert_eq!(empty_session.fg, notice_fg);
    let hint = find_row(
        &rows,
        "2 custom agent type(s) defined — /agents types to list them",
    );
    assert_eq!(hint.fg, notice_fg);

    // 3. Empty current_sid with rows -> falls back to project-wide view (`show_all` banner)
    let p3 = Arc::new(ScriptedSubagents::new(|_| {
        Ok(AgentsPanelView::Rows {
            show_all: false,
            current_sid: String::new(),
            rows: vec![SubagentRow {
                sub_sid: "20261224-000000-abcd1234".into(),
                agent_type: "explore".into(),
                background: false,
                notified: false,
                status: "completed".into(),
                description: "fallback row".into(),
                total_tokens: 7,
            }],
            project_total: 1,
            custom_types_count: 0,
        })
    }));
    let rows = run_panel_commands(
        Some(p3),
        false,
        140,
        &[("/agents", "scope: all project sessions (1 subagents)")],
    )
    .await;
    let banner = find_row(&rows, "scope: all project sessions (1 subagents)");
    assert_eq!(banner.fg, notice_fg);
    let data = find_row(&rows, "abcd1234");
    assert_eq!(data.fg, output_fg);

    // 4. Empty current_sid with zero rows and project_total > 0 -> project-wide empty notice
    let p4 = Arc::new(ScriptedSubagents::new(|_| {
        Ok(AgentsPanelView::Rows {
            show_all: false,
            current_sid: String::new(),
            rows: vec![],
            project_total: 3,
            custom_types_count: 0,
        })
    }));
    let rows = run_panel_commands(
        Some(p4),
        false,
        140,
        &[("/agents", "no subagents in this project yet")],
    )
    .await;
    let empty = find_row(&rows, "no subagents in this project yet");
    assert_eq!(empty.fg, notice_fg);
    assert!(!rows.iter().any(|r| r.text.contains("pass `--all` to see")));
}

#[tokio::test]
async fn agents_panel_renders_rows_table_columns_modes_utf8_and_newline_folding() {
    let palette = dark_palette();
    let notice_fg = palette.muted.fg.unwrap();
    let output_fg = palette.text.fg.unwrap();

    let long_utf8_desc = "中文描述".repeat(15); // 60 Unicode scalars -> 49 + '…' = 50 chars
    let sample_rows = vec![
        SubagentRow {
            sub_sid: "20261224-120000-12345678".into(),
            agent_type: "explore".into(),
            background: true,
            notified: true,
            status: "completed".into(),
            description: "scan repo".into(),
            total_tokens: 42,
        },
        SubagentRow {
            sub_sid: "20261224-120000-aaaa1111".into(),
            agent_type: "plan".into(),
            background: true,
            notified: false,
            status: "active".into(),
            description: "line1\nline2\r\nline3".into(),
            total_tokens: 12345,
        },
        SubagentRow {
            sub_sid: "20261224-120000-1234567890".into(),
            agent_type: "超长自定义代理类型名称测试".into(),
            background: false,
            notified: false,
            status: "interrupted-extra".into(),
            description: long_utf8_desc,
            total_tokens: 0,
        },
        SubagentRow {
            sub_sid: "plain_id_long".into(),
            agent_type: "worker".into(),
            background: false,
            notified: true,
            status: "failed".into(),
            description: "short".into(),
            total_tokens: 99999999,
        },
    ];

    let rows_clone = sample_rows.clone();
    let provider = Arc::new(ScriptedSubagents::new(move |query| match query {
        AgentsQuery::Session => Ok(AgentsPanelView::Rows {
            show_all: false,
            current_sid: "20261224-120000-abcdef01".into(),
            rows: rows_clone.clone(),
            project_total: 4,
            custom_types_count: 3,
        }),
        AgentsQuery::All => Ok(AgentsPanelView::Rows {
            show_all: true,
            current_sid: "20261224-120000-abcdef01".into(),
            rows: rows_clone.clone(),
            project_total: 4,
            custom_types_count: 0,
        }),
        AgentsQuery::Types => unreachable!(),
    }));

    // Session view with custom_types_count == 3
    let rendered = run_panel_commands(
        Some(provider.clone()),
        false,
        220,
        &[("/agents", "scope: current session abcdef01")],
    )
    .await;
    let banner = find_row(
        &rendered,
        "scope: current session abcdef01 (4 subagents) — pass `--all` for project-wide",
    );
    assert_eq!(banner.fg, notice_fg);

    let expected_header = format!(
        "{:<8} {:<11} {:<4} {:<10} {:<50} {:>8}",
        "SUB-SID", "TYPE", "MODE", "STATUS", "DESCRIPTION", "TOKENS"
    );
    let header_idx = rendered
        .iter()
        .position(|r| r.text == expected_header)
        .unwrap_or_else(|| panic!("missing exact header {expected_header:?} in {rendered:?}"));
    assert_eq!(rendered[header_idx].fg, output_fg);

    let expected_row1 = format!(
        "{:<8} {:<11} {:<4} {:<10} {:<50} {:>8}",
        "12345678", "explore", "bg✓", "completed", "scan repo", 42
    );
    let expected_row2 = format!(
        "{:<8} {:<11} {:<4} {:<10} {:<50} {:>8}",
        "aaaa1111", "plan", "bg", "active", "line1 line2  line3", 12345
    );
    let expected_desc3: String = "中文描述"
        .repeat(15)
        .chars()
        .take(49)
        .chain(['…'])
        .collect();
    let expected_row3 = format!(
        "{:<8} {:<11} {:<4} {:<10} {:<50} {:>8}",
        "1234567…", "超长自定义代理类型名…", "-", "interrupt…", expected_desc3, 0
    );
    let expected_row4 = format!(
        "{:<8} {:<11} {:<4} {:<10} {:<50} {:>8}",
        "plain_i…", "worker", "-", "failed", "short", 99999999
    );

    assert_eq!(rendered[header_idx + 1].text, expected_row1);
    assert_eq!(rendered[header_idx + 1].fg, output_fg);
    assert_eq!(rendered[header_idx + 2].text, expected_row2);
    assert_eq!(rendered[header_idx + 2].fg, output_fg);
    assert_eq!(rendered[header_idx + 3].text, expected_row3);
    assert_eq!(rendered[header_idx + 3].fg, output_fg);
    assert_eq!(rendered[header_idx + 4].text, expected_row4);
    assert_eq!(rendered[header_idx + 4].fg, output_fg);

    let hint = find_row(
        &rendered,
        "3 custom agent type(s) defined — /agents types to list them",
    );
    assert_eq!(hint.fg, notice_fg);

    // `--all` view with custom_types_count == 0
    let rendered_all = run_panel_commands(
        Some(provider),
        false,
        140,
        &[("/agents --all", "scope: all project sessions (4 subagents)")],
    )
    .await;
    let all_banner = find_row(&rendered_all, "scope: all project sessions (4 subagents)");
    assert_eq!(all_banner.fg, notice_fg);
    assert!(
        !rendered_all
            .iter()
            .any(|r| r.text.contains("custom agent type(s) defined")),
        "custom_types_count == 0 must not emit hint: {rendered_all:?}"
    );
}

#[tokio::test]
async fn agents_panel_renders_types_under_nosave_with_lanes_and_overrides() {
    let palette = dark_palette();
    let notice_fg = palette.muted.fg.unwrap();
    let output_fg = palette.text.fg.unwrap();

    let long_desc = "类型说明".repeat(20); // 80 scalars -> 59 + '…' = 60 chars
    let provider = Arc::new(ScriptedSubagents::new(move |query| {
        assert_eq!(query, AgentsQuery::Types);
        Ok(AgentsPanelView::Types {
            rows: vec![
                AgentTypeRow {
                    name: "explore".into(),
                    origin: "builtin".into(),
                    provider: String::new(),
                    model: String::new(),
                    effort: String::new(),
                    description: "Read-only codebase exploration".into(),
                    shadowed: vec![],
                },
                AgentTypeRow {
                    name: "reviewer".into(),
                    origin: "project".into(),
                    provider: "openai".into(),
                    model: String::new(),
                    effort: "high".into(),
                    description: "Review\ncode\rchanges".into(),
                    shadowed: vec!["user".into(), "builtin".into()],
                },
                AgentTypeRow {
                    name: "planner".into(),
                    origin: "user".into(),
                    provider: String::new(),
                    model: "gpt-4o".into(),
                    effort: String::new(),
                    description: "Plan work".into(),
                    shadowed: vec![],
                },
                AgentTypeRow {
                    name: "coder".into(),
                    origin: "config".into(),
                    provider: "ds".into(),
                    model: "chat".into(),
                    effort: "max".into(),
                    description: "Fast coder".into(),
                    shadowed: vec!["builtin".into()],
                },
                AgentTypeRow {
                    name: "超长自定义代理类型名称超过十八个字符溢出".into(),
                    origin: "project-x".into(),
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4-5".into(),
                    effort: "high".into(),
                    description: long_desc.clone(),
                    shadowed: vec![],
                },
            ],
        })
    }));

    let rendered = run_panel_commands(
        Some(provider),
        true,
        240,
        &[("/agents types", "5 agent type(s) defined")],
    )
    .await;
    let count_notice = find_row(
        &rendered,
        "5 agent type(s) defined (project > user > config > builtin on name collision)",
    );
    assert_eq!(count_notice.fg, notice_fg);

    let expected_header = format!("{:<18} {:<8} {:<22} DESCRIPTION", "TYPE", "ORIGIN", "LANE");
    let header_idx = rendered
        .iter()
        .position(|r| r.text == expected_header)
        .unwrap_or_else(|| panic!("missing exact types header: {rendered:?}"));
    assert_eq!(rendered[header_idx].fg, output_fg);

    let row1 = format!(
        "{:<18} {:<8} {:<22} {}",
        "explore", "builtin", "inherit", "Read-only codebase exploration"
    );
    let row2 = format!(
        "{:<18} {:<8} {:<22} {}",
        "reviewer", "project", "openai effort=high", "Review code changes"
    );
    let row3 = format!(
        "{:<18} {:<8} {:<22} {}",
        "planner", "user", "gpt-4o", "Plan work"
    );
    let row4 = format!(
        "{:<18} {:<8} {:<22} {}",
        "coder", "config", "ds/chat effort=max", "Fast coder"
    );
    let trunc_name: String = "超长自定义代理类型名称超过十八个字符溢出"
        .chars()
        .take(17)
        .chain(['…'])
        .collect();
    let trunc_lane: String = "anthropic/claude-sonnet-4-5 effort=high"
        .chars()
        .take(21)
        .chain(['…'])
        .collect();
    let trunc_desc: String = "类型说明"
        .repeat(20)
        .chars()
        .take(59)
        .chain(['…'])
        .collect();
    let row5 = format!(
        "{:<18} {:<8} {:<22} {}",
        trunc_name, "project…", trunc_lane, trunc_desc
    );

    assert_eq!(rendered[header_idx + 1].text, row1);
    assert_eq!(rendered[header_idx + 2].text, row2);
    assert_eq!(rendered[header_idx + 3].text, row3);
    assert_eq!(rendered[header_idx + 4].text, row4);
    assert_eq!(rendered[header_idx + 5].text, row5);
    for i in 1..=5 {
        assert_eq!(rendered[header_idx + i].fg, output_fg);
    }

    let ov1 = find_row(&rendered, "reviewer overrides: user, builtin");
    assert_eq!(ov1.text, "reviewer overrides: user, builtin");
    assert_eq!(ov1.fg, notice_fg);

    let ov2 = find_row(&rendered, "coder overrides: builtin");
    assert_eq!(ov2.text, "coder overrides: builtin");
    assert_eq!(ov2.fg, notice_fg);

    assert!(
        !rendered
            .iter()
            .any(|r| r.text.contains("explore overrides:") || r.text.contains("planner overrides:")),
        "non-shadowed types must not emit overrides lines: {rendered:?}"
    );
}

// ---------------------------------------------------------------------------
// 3. Status bar badges (`agents N` / `bg done M`), narrow clipping, & zero-delay sync
// ---------------------------------------------------------------------------

#[test]
fn statusbar_badges_visibility_colors_ascii_and_narrowing_priority() {
    let stream = Stream::default();

    // 1. Both zero -> hidden
    let empty_line = Status {
        model: "deepseek-chat".into(),
        agents: 0,
        bg_done: 0,
        ..Default::default()
    }
    .render(
        160,
        ThemeKind::Dark,
        Default::default(),
        &stream,
        Duration::ZERO,
    )
    .to_string();
    assert!(!empty_line.contains("agents"), "{empty_line}");
    assert!(!empty_line.contains("bg done"), "{empty_line}");

    // 2. Both non-zero -> ASCII labels, exact theme colors, strict width bound
    let populated = Status {
        model: "deepseek-chat".into(),
        agents: 3,
        bg_done: 2,
        cron: Some("cron 1".into()),
        ..Default::default()
    };
    for (theme, expected_agents_fg, expected_bg_fg) in [
        (ThemeKind::Dark, Color::LightGreen, Color::LightYellow),
        (ThemeKind::Light, Color::Green, Color::Rgb(145, 87, 0)),
    ] {
        let line = populated.render(160, theme, Default::default(), &stream, Duration::ZERO);
        let agents_span = line
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "agents 3")
            .expect("agents 3 span");
        assert!(agents_span.content.is_ascii());
        assert_eq!(agents_span.style.fg, Some(expected_agents_fg));

        let bg_span = line
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "bg done 2")
            .expect("bg done 2 span");
        assert!(bg_span.content.is_ascii());
        assert_eq!(bg_span.style.fg, Some(expected_bg_fg));
    }

    // Width bound across 0..=160
    for width in 0..=160 {
        let line = populated.render(
            width,
            ThemeKind::Dark,
            Default::default(),
            &stream,
            Duration::ZERO,
        );
        assert!(
            line.width() <= usize::from(width),
            "width={width}, line.width()={}, line={line:?}",
            line.width()
        );
    }

    // Narrowing priority: LOW (`cron`, `off-peak`, `ctx`) drops before MEDIUM (`bg done 2`, `agents 3`, `cost`, `cache`),
    // and rightmost MEDIUM drops first (`bg done 2` before `agents 3`).
    let min_width = |needle: &str| {
        (10..=160)
            .find(|&w| {
                populated
                    .render(
                        w,
                        ThemeKind::Dark,
                        Default::default(),
                        &stream,
                        Duration::ZERO,
                    )
                    .to_string()
                    .contains(needle)
            })
            .unwrap_or_else(|| panic!("never found {needle:?}"))
    };
    let w_cache = min_width("cache");
    let w_cost = min_width("cost");
    let w_agents = min_width("agents 3");
    let w_bg_done = min_width("bg done 2");
    let w_ctx = min_width("ctx");
    let w_cron = min_width("cron");
    assert!(
        w_cache < w_cost
            && w_cost < w_agents
            && w_agents < w_bg_done
            && w_bg_done < w_ctx
            && w_ctx < w_cron,
        "unexpected narrowing order: cache={w_cache}, cost={w_cost}, agents={w_agents}, bg_done={w_bg_done}, ctx={w_ctx}, cron={w_cron}"
    );
}

#[tokio::test]
async fn drive_syncs_badges_with_zero_frame_delay_across_switches_and_wake() {
    let subagents = Arc::new(ScriptedSubagents::with_state((1, 0), None));
    let host = Arc::new(SessionSwitchHost::new("sid-branch"));

    let (tx, inputs) = mpsc::channel(16);
    let (wake_tx, wake_rx) = mpsc::channel(8);
    let (_cancel_src, signal) = CancelSource::new();
    let mut channels = LoopChannels::minimal(signal.clone());
    channels.terminal_rx = Some(inputs);
    channels.m4_wake_rx = Some(wake_rx);
    // Long period guarantees StatusBarTick never fires during the test.
    channels.status_bar_period = Duration::from_secs(3600);

    let mut opts = TuiOptions::new(Arc::new(DummyAgent));
    opts.m4_slots.subagents = Some(subagents.clone());
    let runtime = Runtime::new(opts, host.clone(), TurnCancelSlot::new(signal));

    let mut terminal =
        InlineTerminal::from_backend(TestBackend::new(140, 24), 1).expect("TestBackend");
    let backend = terminal.shared_backend().clone();
    let mut model = Model::new(Startup {
        interactive: true,
        session_id: "sid-init".into(),
        theme: Some(ThemeKind::Dark),
        ..Default::default()
    });
    let mut out = Vec::new();

    let drive_task = tokio::spawn(async move {
        drive(&mut terminal, &mut model, runtime, channels, &mut out)
            .await
            .unwrap();
    });

    let last_status_line = || {
        backend.with(|b| {
            buffer_to_lines(b.buffer())
                .into_iter()
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap_or_default()
        })
    };

    // Initial frame immediately reflects (1, 0) without waiting for StatusBarTick.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let line = last_status_line();
            if line.contains("agents 1") {
                assert!(!line.contains("bg done"), "{line}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("initial statusbar sync");

    // 1. `/branch` (Deferred::ProductSwitch with Switch carrying 0, 0) syncs immediately to (2, 1).
    subagents.set_badges(2, 1);
    tx.send(TerminalInput::Paste("/branch".into()))
        .await
        .unwrap();
    tx.send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let line = last_status_line();
            if host.switch_count() >= 1 && line.contains("agents 2") && line.contains("bg done 1") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("zero-delay badges after /branch");

    // 2. `/compact` (Deferred::ProductSwitch) syncs immediately to (1, 2).
    host.set_next_sid("sid-compact");
    subagents.set_badges(1, 2);
    tx.send(TerminalInput::Paste("/compact".into()))
        .await
        .unwrap();
    tx.send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let line = last_status_line();
            if host.switch_count() >= 2 && line.contains("agents 1") && line.contains("bg done 2") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("zero-delay badges after /compact");

    // 3. `/clear` (Deferred::ProductSwitch { clear: true }) syncs immediately to (3, 0).
    host.set_next_sid("sid-clear");
    subagents.set_badges(3, 0);
    tx.send(TerminalInput::Paste("/clear".into()))
        .await
        .unwrap();
    tx.send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let line = last_status_line();
            if host.switch_count() >= 3 && line.contains("agents 3") && !line.contains("bg done") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("zero-delay badges after /clear");

    // 4. `M4Wake` syncs immediately to (0, 4).
    subagents.set_badges(0, 4);
    wake_tx
        .send(M4WakeEvent {
            source: "subagent".into(),
            summary: String::new(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let line = last_status_line();
            if line.contains("bg done 4") {
                assert!(!line.contains("agents "), "{line}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("zero-delay statusbar sync on M4Wake");

    drop(wake_tx);
    drop(tx);
    drive_task.await.unwrap();
}

// ---------------------------------------------------------------------------
// 4. `M4Wake` wake announcement, 60-scalar truncation, dedup & consumption reset
// ---------------------------------------------------------------------------

#[test]
fn model_update_m4_wake_empty_summary_returns_no_effects() {
    let mut h = TestHarness::new(
        80,
        24,
        1,
        Model::new(Startup {
            interactive: true,
            ..Default::default()
        }),
    );
    assert!(
        h.send(
            CoreMsg::M4Wake(M4WakeEvent {
                source: "subagent".into(),
                summary: String::new(),
            })
            .into()
        )
        .is_empty()
    );
    assert!(
        h.send(
            CoreMsg::M4Wake(M4WakeEvent {
                source: "cron".into(),
                summary: String::new(),
            })
            .into()
        )
        .is_empty()
    );
    assert!(matches!(
        h.send(
            CoreMsg::M4Wake(M4WakeEvent {
                source: "subagent".into(),
                summary: "ready".into(),
            })
            .into()
        )
        .as_slice(),
        [Effect::Commit(Block::Notice(s))] if s == "ready"
    ));
}

#[tokio::test]
async fn drive_m4_wake_peeks_truncates_dedups_across_switch_and_resets_when_consumed() {
    let palette = dark_palette();
    let notice_fg = palette.muted.fg.unwrap();

    // Description: "line1\n" (6 chars after folding '\n' -> ' ') + 65 '甲' = 71 Unicode scalars (> 60).
    let long_desc = format!("line1\n{}", "甲".repeat(65));
    let preview = SubagentNoticePreview {
        sub_sid: "20261224-120000-deadbeef".into(),
        status: "completed".into(),
        description: long_desc,
    };
    let expected_trunc_desc = format!("line1 {}…", "甲".repeat(54));
    let expected_wake_line = format!(
        "  ⤴ background agent completed: {expected_trunc_desc} — send any message to ingest the result"
    );

    let subagents = Arc::new(ScriptedSubagents::with_state((0, 1), Some(preview.clone())));
    let host = Arc::new(SessionSwitchHost::new("sid-branch"));

    let (tx, inputs) = mpsc::channel(16);
    let (wake_tx, wake_rx) = mpsc::channel(8);
    let (_cancel_src, signal) = CancelSource::new();
    let mut channels = LoopChannels::minimal(signal.clone());
    channels.terminal_rx = Some(inputs);
    channels.m4_wake_rx = Some(wake_rx);
    channels.status_bar_period = Duration::from_secs(3600);

    let mut opts = TuiOptions::new(Arc::new(DummyAgent));
    opts.m4_slots.subagents = Some(subagents.clone());
    let runtime = Runtime::new(opts, host.clone(), TurnCancelSlot::new(signal));

    let mut terminal =
        InlineTerminal::from_backend(TestBackend::new(220, 30), 1).expect("TestBackend");
    let backend = terminal.shared_backend().clone();
    let mut model = Model::new(Startup {
        interactive: true,
        session_id: "sid-init".into(),
        theme: Some(ThemeKind::Dark),
        ..Default::default()
    });
    let mut out = Vec::new();

    let drive_task = tokio::spawn(async move {
        drive(&mut terminal, &mut model, runtime, channels, &mut out)
            .await
            .unwrap();
    });

    let count_wake_lines = || {
        backend.with(|b| {
            all_styled_rows(b)
                .into_iter()
                .filter(|r| r.text.contains("⤴ background agent"))
                .collect::<Vec<_>>()
        })
    };

    // 1. First M4Wake -> PEEKs latest_pending_notice, commits truncated single-line Notice.
    wake_tx
        .send(M4WakeEvent {
            source: "subagent".into(),
            summary: String::new(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while count_wake_lines().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("first wake notice committed");

    let committed = count_wake_lines();
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].text, expected_wake_line);
    assert_eq!(committed[0].fg, notice_fg);
    assert_eq!(subagents.peek_calls.load(Ordering::SeqCst), 1);

    // 2. Duplicate M4Wake for same sub_sid -> deduplicated.
    wake_tx
        .send(M4WakeEvent {
            source: "subagent".into(),
            summary: String::new(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while subagents.peek_calls.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("duplicate wake peeked");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(count_wake_lines().len(), 1);

    // 3. `/branch` and `/compact` session switches do NOT reset last_announced_sub_sid while bg_done > 0.
    tx.send(TerminalInput::Paste("/branch".into()))
        .await
        .unwrap();
    tx.send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while host.switch_count() < 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("/branch completed");
    tokio::time::sleep(Duration::from_millis(20)).await;

    wake_tx
        .send(M4WakeEvent {
            source: "subagent".into(),
            summary: String::new(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while subagents.peek_calls.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        count_wake_lines().len(),
        1,
        "/branch must not cause duplicate wake notice"
    );

    host.set_next_sid("sid-compact");
    tx.send(TerminalInput::Paste("/compact".into()))
        .await
        .unwrap();
    tx.send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while host.switch_count() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("/compact completed");
    tokio::time::sleep(Duration::from_millis(20)).await;

    wake_tx
        .send(M4WakeEvent {
            source: "subagent".into(),
            summary: String::new(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while subagents.peek_calls.load(Ordering::SeqCst) < 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        count_wake_lines().len(),
        1,
        "/compact must not cause duplicate wake notice"
    );

    // 4. Non-subagent source with empty summary does not peek or commit blank notice.
    wake_tx
        .send(M4WakeEvent {
            source: "cron".into(),
            summary: String::new(),
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(subagents.peek_calls.load(Ordering::SeqCst), 4);
    assert_eq!(count_wake_lines().len(), 1);

    // 5. Consumption: bg_done drops to 0 and notice becomes None -> badge clears and dedup resets.
    subagents.set_badges(0, 0);
    subagents.set_notice(None);
    wake_tx
        .send(M4WakeEvent {
            source: "subagent".into(),
            summary: String::new(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let status = backend.with(|b| {
                buffer_to_lines(b.buffer())
                    .into_iter()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or_default()
            });
            if !status.contains("bg done") && subagents.peek_calls.load(Ordering::SeqCst) >= 5 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("bg_done cleared to 0");
    assert_eq!(count_wake_lines().len(), 1);

    // 6. After reset, a new notice (even reusing the same sub_sid) announces again and updates badge.
    subagents.set_badges(0, 1);
    subagents.set_notice(Some(preview));
    wake_tx
        .send(M4WakeEvent {
            source: "subagent".into(),
            summary: String::new(),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while count_wake_lines().len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("post-reset wake notice committed");

    let status_after = backend.with(|b| {
        buffer_to_lines(b.buffer())
            .into_iter()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or_default()
    });
    assert!(status_after.contains("bg done 1"), "{status_after:?}");

    drop(wake_tx);
    drop(tx);
    drive_task.await.unwrap();
}
