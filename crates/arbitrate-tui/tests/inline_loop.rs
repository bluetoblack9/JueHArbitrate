//! Acceptance tests for Task 2 (S1 + S3): Inline dynamic viewport, oversized live
//! stream chunking, multi-source `tokio::select!` cancellation/backpressure, and
//! re-entrant terminal restoration + isolated panic hook verification.

use std::io;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use arbitrate_agent::Event;
use arbitrate_agent::agent::SummaryError;
use arbitrate_core::types::{FilePart, ImagePart, Message, Usage};
use arbitrate_tools::askuser::SingleAskCallback;
use arbitrate_tools::callbacks::{
    ApprovalCallback, ApprovalDecision, ApprovalRequest, AskAnswer, AskQuestion, AskUserCallback,
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use arbitrate_tui::elm::{AppModel, CoreEffect, CoreMsg, M4WakeEvent};
use arbitrate_tui::loop_driver::{
    ActiveTurn, BlockingInputSource, ChannelApprovalAdapter, ChannelBatchAskAdapter,
    ChannelSingleAskAdapter, InputPoll, InputReaderHandle, LoopChannels,
    TERMINAL_EVENT_CHANNEL_CAPACITY, TerminalInput, TurnCancelSlot, run_event_loop,
    run_signal_coordinator,
};
use arbitrate_tui::ports::{AgentHandle, BoxFuture, PredictionToken};
use arbitrate_tui::terminal::{
    InlineTerminal, LiveStreamChunker, RestoreCoordinator, TerminalOps, active_open_fence,
    global_coordinator, install_panic_hook,
};
use arbitrate_tui::test_driver::{TestHarness, buffer_to_lines, line_to_plain_string};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::backend::TestBackend;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use tokio::sync::mpsc;

// ---------------------------------------------------------------------------
// 1. Dynamic height grow & shrink without residual artifacts, zero-size pause,
//    and resize without re-committing scrollback history.
// ---------------------------------------------------------------------------

struct ModalToggleModel {
    rows: u16,
    label: String,
}

impl AppModel for ModalToggleModel {
    type Msg = u16;
    type Effect = CoreEffect;

    fn update(&mut self, rows: u16) -> Vec<CoreEffect> {
        self.rows = rows;
        self.label = format!("height={rows}");
        Vec::new()
    }

    fn desired_height(&self, _width: u16, max_height: u16) -> u16 {
        self.rows.min(max_height)
    }

    fn render(&self, frame: &mut Frame<'_>) {
        let mut lines = Vec::new();
        for idx in 0..frame.area().height {
            lines.push(Line::from(format!("{} row-{idx}", self.label)));
        }
        frame.render_widget(Paragraph::new(lines), frame.area());
    }
}

#[test]
fn inline_dynamic_height_grow_and_shrink_leaves_no_artifacts() {
    let mut harness = TestHarness::new(
        80,
        24,
        3,
        ModalToggleModel {
            rows: 3,
            label: "init".into(),
        },
    );
    harness.commit_scrollback(vec![Line::from("committed history line 1")]);
    assert!(harness.render());
    assert_eq!(harness.terminal().viewport_height(), 3);
    harness.assert_no_line_overflow();

    // Expand menu / modal to 10 rows and verify viewport stays anchored immediately below history
    // (row 0 = committed history line 1, row 1 = height=10 row-0, zero blank drift rows).
    harness.send(10);
    assert!(harness.render());
    assert_eq!(harness.terminal().viewport_height(), 10);
    let rows_grown = buffer_to_lines(&harness.screen_buffer());
    assert!(rows_grown[0].starts_with("committed history line 1"));
    assert!(
        rows_grown[1].starts_with("height=10 row-0"),
        "viewport drifted downward on grow:\n{}",
        rows_grown.join("\n")
    );
    assert!(rows_grown[10].starts_with("height=10 row-9"));
    assert_eq!(
        harness.backend_scrollback_buffer().area.height,
        0,
        "grow within screen height must not push blank rows into scrollback"
    );
    harness.assert_no_line_overflow();

    // Shrink back to 2 rows (closing modal): viewport must stay anchored at row 1 directly under
    // history with zero blank gap and zero residual lower rows.
    harness.send(2);
    assert!(harness.render());
    assert_eq!(harness.terminal().viewport_height(), 2);
    let rows_shrunk = buffer_to_lines(&harness.screen_buffer());
    assert!(rows_shrunk[0].starts_with("committed history line 1"));
    assert!(
        rows_shrunk[1].starts_with("height=2 row-0"),
        "viewport drifted downward on shrink:\n{}",
        rows_shrunk.join("\n")
    );
    assert!(rows_shrunk[2].starts_with("height=2 row-1"));
    for (idx, row) in rows_shrunk.iter().enumerate().skip(3) {
        assert!(
            row.trim().is_empty(),
            "shrunk viewport left residual artifact on row {idx}: {row:?}"
        );
    }
    assert_eq!(
        harness.backend_scrollback_buffer().area.height,
        0,
        "grow/shrink cycle must not pollute scrollback"
    );
    harness.assert_no_line_overflow();

    // Request larger than terminal height -> clamped strictly to 24 (never exceeds term height).
    harness.send(40);
    assert!(harness.render());
    assert_eq!(harness.terminal().viewport_height(), 24);
    harness.assert_no_line_overflow();

    // Shrink back to 2 rows after max-height frame: no residual lower rows.
    harness.send(2);
    assert!(harness.render());
    assert_eq!(harness.terminal().viewport_height(), 2);
    let screen = harness.render_to_string();
    assert!(screen.contains("height=2 row-0"));
    assert!(screen.contains("height=2 row-1"));
    assert!(
        !screen.contains("height=40") && !screen.contains("height=10") && !screen.contains("row-2"),
        "shrunk viewport left residual artifacts:\n{screen}"
    );
    harness.assert_no_line_overflow();

    // Vertical terminal shrink (24 -> 6) then re-expand (6 -> 24) while requesting height=6:
    // InlineTerminal must stay synchronized with ratatui's real viewport_area.height.
    harness.send(10);
    assert!(harness.render());
    assert_eq!(harness.terminal().viewport_height(), 10);
    harness.resize(80, 6);
    harness.send(6);
    assert!(harness.render());
    assert_eq!(harness.terminal().viewport_height(), 6);
    harness.resize(80, 24);
    harness.send(6);
    assert!(harness.render());
    assert_eq!(harness.terminal().viewport_height(), 6);
    let after_reexpand = harness.render_to_string();
    assert!(after_reexpand.contains("height=6 row-5"));
    assert!(
        !after_reexpand.contains("row-6"),
        "stale 10-row viewport leaked after shrink-then-expand:\n{after_reexpand}"
    );

    // Zero-size terminal pauses drawing cleanly without panic.
    harness.resize(0, 0);
    assert!(!harness.render());
    harness.resize(80, 0);
    assert!(!harness.render());

    // Resize back to valid size: committed scrollback count must not duplicate on resize.
    let commits_before = harness.committed_scrollback().len();
    harness.resize(60, 20);
    assert!(harness.render());
    assert_eq!(harness.committed_scrollback().len(), commits_before);
    assert!(harness.terminal().viewport_height() <= 20);
    harness.assert_no_line_overflow();
}

// ---------------------------------------------------------------------------
// 2. Oversized live stream chunking: plain text, deferred unclosed fence,
//    2x hard limit forced split with fence continuation, full message retained,
//    zero duplicates / dropped lines.
// ---------------------------------------------------------------------------

struct StreamRenderModel {
    live_lines: Vec<Line<'static>>,
}

impl AppModel for StreamRenderModel {
    type Msg = Vec<Line<'static>>;
    type Effect = CoreEffect;

    fn update(&mut self, msg: Vec<Line<'static>>) -> Vec<CoreEffect> {
        self.live_lines = msg;
        Vec::new()
    }

    fn desired_height(&self, _width: u16, max_height: u16) -> u16 {
        let wanted = u16::try_from(self.live_lines.len()).unwrap_or(u16::MAX);
        wanted.clamp(1, max_height)
    }

    fn render(&self, frame: &mut Frame<'_>) {
        frame.render_widget(Paragraph::new(self.live_lines.clone()), frame.area());
    }
}

fn plain_lines(src: &str) -> Vec<Line<'static>> {
    src.lines()
        .map(|line| Line::from(line.to_owned()))
        .collect()
}

fn code_block_aware_lines(src: &str) -> Vec<Line<'static>> {
    let mut in_fence = false;
    let mut lang = String::new();
    let mut out = Vec::new();
    for raw in src.lines() {
        let trimmed = raw.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            if !in_fence {
                in_fence = true;
                lang = rest.trim().to_owned();
            } else {
                in_fence = false;
                lang.clear();
            }
            continue;
        }
        if in_fence {
            out.push(Line::from(format!("[{lang}] {raw}")));
        } else {
            out.push(Line::from(raw.to_owned()));
        }
    }
    out
}

#[test]
fn oversized_live_stream_commits_chunks_within_terminal_height() {
    let term_height: u16 = 10;
    let threshold: usize = 6;
    let mut harness = TestHarness::new(
        80,
        term_height,
        2,
        StreamRenderModel {
            live_lines: Vec::new(),
        },
    );

    // Case A: plain text stream exceeding terminal height triggers chunk commits while
    // keeping live viewport strictly <= term_height, and final flush has zero duplication/drops.
    let mut chunker = LiveStreamChunker::new();
    let mut expected_plain = String::new();
    for i in 0..20 {
        let delta = format!("plain-line-{i:02}\n");
        expected_plain.push_str(&delta);
        if let Some(chunk) = chunker.push_delta(&delta, threshold, plain_lines, |s| {
            active_open_fence(s).is_some()
        }) {
            harness.commit_scrollback(chunk);
        }
        let tail = chunker.render_live_tail(usize::from(term_height), plain_lines);
        harness.send(tail);
        harness.render();
        assert!(harness.terminal().viewport_height() <= term_height);
    }
    if let Some(tail) = chunker.finish(plain_lines) {
        harness.commit_scrollback(tail);
    }
    assert!(chunker.is_chunked());
    assert_eq!(chunker.full_text(), expected_plain);
    let committed_plain = harness.committed_lines_text();
    let want_plain: Vec<String> = (0..20).map(|i| format!("plain-line-{i:02}")).collect();
    assert_eq!(committed_plain, want_plain);
    assert!(harness.full_backend_text().contains("plain-line-19"));

    // Case B: unclosed fence defers split until fence closes, keeping live tail capped.
    let mut fence_chunker = LiveStreamChunker::new();
    let mut fence_commits: Vec<String> = Vec::new();
    let open = "```rust\n".to_owned()
        + &(0..8)
            .map(|i| format!("let x{i} = {i};\n"))
            .collect::<String>();
    assert!(
        fence_chunker
            .push_delta(&open, threshold, code_block_aware_lines, |s| {
                active_open_fence(s).is_some()
            })
            .is_none(),
        "unclosed fence below 2x threshold must defer chunk commit"
    );
    // While deferred, live tail is strictly clamped to term_height.
    let visible = fence_chunker.render_live_tail(4, code_block_aware_lines);
    assert_eq!(visible.len(), 4);
    assert_eq!(line_to_plain_string(&visible[3]), "[rust] let x7 = 7;");

    // Closing the fence triggers commit immediately.
    let committed = fence_chunker
        .push_delta("```\n", threshold, code_block_aware_lines, |s| {
            active_open_fence(s).is_some()
        })
        .expect("closing fence above threshold must commit");
    fence_commits.extend(committed.iter().map(line_to_plain_string));
    assert!(fence_chunker.finish(code_block_aware_lines).is_none());
    let expected_fence_lines: Vec<String> =
        (0..8).map(|i| format!("[rust] let x{i} = {i};")).collect();
    assert_eq!(fence_commits, expected_fence_lines);

    // Case C: pathological unclosed fence >= 2x threshold forces a split on complete lines
    // and carries the fence language context into the continuation chunk.
    let mut hard_chunker = LiveStreamChunker::new();
    let mut hard_commits: Vec<String> = Vec::new();
    let mut raw_hard = String::from("```rust\n");
    for i in 0..15 {
        raw_hard.push_str(&format!("fn f{i}() {{}}\n"));
    }
    let forced = hard_chunker
        .push_delta(&raw_hard, threshold, code_block_aware_lines, |s| {
            active_open_fence(s).is_some()
        })
        .expect("reaching 2x threshold inside unclosed fence must force commit");
    assert!(hard_chunker.has_continuation_fence());
    hard_commits.extend(forced.iter().map(line_to_plain_string));

    // Continuation lines still inherit `[rust]` fence context until closed.
    let cont = "fn tail_a() {}\nfn tail_b() {}\n```\n";
    let _ = hard_chunker.push_delta(cont, threshold, code_block_aware_lines, |s| {
        active_open_fence(s).is_some()
    });
    if let Some(tail) = hard_chunker.finish(code_block_aware_lines) {
        hard_commits.extend(tail.iter().map(line_to_plain_string));
    }
    assert_eq!(hard_chunker.full_text(), format!("{raw_hard}{cont}"));
    let mut expected_hard: Vec<String> =
        (0..15).map(|i| format!("[rust] fn f{i}() {{}}")).collect();
    expected_hard.push("[rust] fn tail_a() {}".into());
    expected_hard.push("[rust] fn tail_b() {}".into());
    assert_eq!(hard_commits, expected_hard);

    // Case D: token-by-token sub-line streaming must NOT split words mid-line or tear a
    // fence opener (`"``"` followed by `"`rust\n"`).
    let mut subline_chunker = LiveStreamChunker::new();
    let mut subline_commits: Vec<String> = Vec::new();
    for i in 0..5 {
        assert!(
            subline_chunker
                .push_delta(&format!("line-{i}\n"), 6, code_block_aware_lines, |s| {
                    active_open_fence(s).is_some()
                })
                .is_none()
        );
    }
    let pre_fence = subline_chunker
        .push_delta("``", 6, code_block_aware_lines, |s| {
            active_open_fence(s).is_some()
        })
        .expect("complete lines before partial token should commit");
    subline_commits.extend(pre_fence.iter().map(line_to_plain_string));
    assert_eq!(subline_chunker.live_text(), "``");
    let _ = subline_chunker.push_delta(
        "`rust\nlet ok = 1;\n```\n",
        6,
        code_block_aware_lines,
        |s| active_open_fence(s).is_some(),
    );
    if let Some(tail) = subline_chunker.finish(code_block_aware_lines) {
        subline_commits.extend(tail.iter().map(line_to_plain_string));
    }
    assert_eq!(
        subline_commits,
        vec![
            "line-0",
            "line-1",
            "line-2",
            "line-3",
            "line-4",
            "[rust] let ok = 1;"
        ]
    );

    // Case E: single huge line inside unclosed fence hitting hard limit must emit non-empty lines
    // and shrink live_text (never return `Some(vec![])`).
    let mut huge_chunker = LiveStreamChunker::new();
    let huge_src = format!("```rust\n{}", "x".repeat(400));
    let wrapped_render = |s: &str| {
        arbitrate_tui::markdown::render_markdown(s, 20, arbitrate_tui::markdown::ThemeKind::Dark)
    };
    let forced_huge = huge_chunker
        .push_delta(&huge_src, 4, wrapped_render, |s| {
            active_open_fence(s).is_some()
        })
        .expect("single huge fenced line above 2x threshold must force commit");
    assert!(!forced_huge.is_empty());
    assert!(huge_chunker.live_text().is_empty());
    assert!(huge_chunker.has_continuation_fence());
}

// ---------------------------------------------------------------------------
// 3. Cancellation-safe approval / single-ask / batch-ask adapters,
//    turn cancel vs full shutdown, and full-queue input reader shutdown < 1s.
// ---------------------------------------------------------------------------

struct StubAgent {
    cancel_calls: AtomicUsize,
    wait_idle_calls: AtomicUsize,
    idle_ready: Arc<AtomicBool>,
}

impl StubAgent {
    fn new() -> Self {
        Self {
            cancel_calls: AtomicUsize::new(0),
            wait_idle_calls: AtomicUsize::new(0),
            idle_ready: Arc::new(AtomicBool::new(true)),
        }
    }
}

impl AgentHandle for StubAgent {
    fn prompt(&self, _text: &str, _cancel: CancelSignal) -> Result<mpsc::Receiver<Event>, String> {
        let (_tx, rx) = mpsc::channel(4);
        Ok(rx)
    }

    fn prompt_files(
        &self,
        _text: &str,
        _images: Vec<ImagePart>,
        _files: Vec<FilePart>,
        _cancel: CancelSignal,
    ) -> Result<mpsc::Receiver<Event>, String> {
        let (_tx, rx) = mpsc::channel(4);
        Ok(rx)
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
        _token: PredictionToken,
        _prediction: String,
        _cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<bool, String>> {
        Box::pin(async { Ok(false) })
    }

    fn cancel(&self) {
        self.cancel_calls.fetch_add(1, Ordering::SeqCst);
    }

    fn wait_idle(&self) -> BoxFuture<'_, ()> {
        self.wait_idle_calls.fetch_add(1, Ordering::SeqCst);
        let ready = Arc::clone(&self.idle_ready);
        Box::pin(async move {
            while !ready.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
    }
}

struct FloodingInputSource;

impl BlockingInputSource for FloodingInputSource {
    fn poll_next(&mut self, _timeout: Duration) -> InputPoll {
        InputPoll::Ready(TerminalInput::Key(KeyEvent::from(KeyCode::Char('x'))))
    }
}

struct TurnCancelLoopModel {
    stream_ended: bool,
    keys_after_end: Vec<char>,
}

impl AppModel for TurnCancelLoopModel {
    type Msg = CoreMsg;
    type Effect = CoreEffect;

    fn update(&mut self, msg: CoreMsg) -> Vec<CoreEffect> {
        match msg {
            CoreMsg::Key(k) if k.code == KeyCode::Esc && !self.stream_ended => {
                vec![CoreEffect::CancelActiveTurn]
            }
            CoreMsg::Key(k) if k.code == KeyCode::Char('q') => vec![CoreEffect::Quit],
            CoreMsg::Key(k) => {
                if let KeyCode::Char(c) = k.code
                    && self.stream_ended
                {
                    self.keys_after_end.push(c);
                }
                Vec::new()
            }
            CoreMsg::StreamEnded => {
                self.stream_ended = true;
                Vec::new()
            }
            CoreMsg::ExternalCancel => vec![CoreEffect::Quit],
            _ => Vec::new(),
        }
    }

    fn desired_height(&self, _width: u16, max_height: u16) -> u16 {
        2.min(max_height)
    }

    fn render(&self, frame: &mut Frame<'_>) {
        frame.render_widget(
            Paragraph::new(format!(
                "ended={} keys={:?}",
                self.stream_ended, self.keys_after_end
            )),
            frame.area(),
        );
    }
}

fn sample_question(id: &str) -> AskQuestion {
    AskQuestion {
        id: id.into(),
        header: None,
        prompt: format!("prompt {id}"),
        multi_select: false,
        options: Vec::new(),
    }
}

#[tokio::test]
async fn select_loop_cancels_in_flight_approval_without_deadlock() {
    // --- A. ApprovalCallback: blocked enqueue, awaiting reply, and channel disconnect ---
    let (approval_tx, mut approval_rx) = mpsc::channel(1);
    let (turn_cancel_src, turn_cancel_sig) = CancelSource::new();
    let slot = TurnCancelSlot::new(turn_cancel_sig);
    let approval_adapter = Arc::new(ChannelApprovalAdapter::new(
        approval_tx.clone(),
        slot.clone(),
    ));

    let req = ApprovalRequest {
        kind: "bash".into(),
        path: None,
        command: Some("rm -rf /tmp/x".into()),
        diff: None,
        summary: "run bash".into(),
    };

    // Fill queue capacity=1 so second enqueue blocks.
    let (dummy_tx, _dummy_rx) = tokio::sync::oneshot::channel();
    approval_tx
        .send(arbitrate_tui::elm::PendingApproval {
            request: req.clone(),
            reply: dummy_tx,
        })
        .await
        .unwrap();

    let adapter_enqueue = Arc::clone(&approval_adapter);
    let req_clone = req.clone();
    let blocked_enqueue = tokio::spawn(async move { adapter_enqueue.approve(&req_clone).await });
    tokio::task::yield_now().await;
    turn_cancel_src.cancel();
    let decision = tokio::time::timeout(Duration::from_millis(500), blocked_enqueue)
        .await
        .expect("blocked enqueue must not deadlock")
        .unwrap()
        .unwrap();
    assert!(matches!(decision, ApprovalDecision::Deny { .. }));

    // Fresh turn: awaiting reply cancelled while UI holds PendingApproval.
    let _ = approval_rx.recv().await;
    let (turn2_src, turn2_sig) = CancelSource::new();
    slot.set(turn2_sig);
    let adapter_wait = Arc::clone(&approval_adapter);
    let req_clone = req.clone();
    let waiting_reply = tokio::spawn(async move { adapter_wait.approve(&req_clone).await });
    let _held = approval_rx.recv().await.unwrap();
    turn2_src.cancel();
    let decision = tokio::time::timeout(Duration::from_millis(500), waiting_reply)
        .await
        .expect("awaiting approval reply must cancel cleanly")
        .unwrap()
        .unwrap();
    assert!(matches!(decision, ApprovalDecision::Deny { .. }));

    // Fresh turn: UI disconnects without replying -> Deny.
    let (_turn3_src, turn3_sig) = CancelSource::new();
    slot.set(turn3_sig);
    drop(approval_rx);
    let decision = approval_adapter.approve(&req).await.unwrap();
    assert!(matches!(decision, ApprovalDecision::Deny { .. }));

    // --- B. SingleAskCallback: blocked enqueue, awaiting reply, disconnect ---
    let (single_tx, mut single_rx) = mpsc::channel(1);
    let (s_src, s_sig) = CancelSource::new();
    slot.set(s_sig);
    let single_adapter = Arc::new(ChannelSingleAskAdapter::new(
        single_tx.clone(),
        slot.clone(),
    ));
    let q1 = sample_question("q1");

    let (d_tx, _d_rx) = tokio::sync::oneshot::channel();
    single_tx
        .send(arbitrate_tui::elm::PendingSingleAsk {
            question: q1.clone(),
            reply: d_tx,
        })
        .await
        .unwrap();
    let sa = Arc::clone(&single_adapter);
    let q1c = q1.clone();
    let h = tokio::spawn(async move { sa.ask_one(&q1c).await });
    tokio::task::yield_now().await;
    s_src.cancel();
    let ans = tokio::time::timeout(Duration::from_millis(500), h)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(ans.cancelled);

    let _ = single_rx.recv().await;
    let (s2_src, s2_sig) = CancelSource::new();
    slot.set(s2_sig);
    let sa = Arc::clone(&single_adapter);
    let q1c = q1.clone();
    let h = tokio::spawn(async move { sa.ask_one(&q1c).await });
    let pending_single = single_rx.recv().await.unwrap();
    // Drop reply sender to test disconnect path before cancel.
    drop(pending_single);
    let ans = h.await.unwrap().unwrap();
    assert!(ans.cancelled);
    drop(s2_src);

    // --- C. AskUserCallback (batch): partial answer recorded via PendingBatchAsk.progress
    //        (pure Elm boundary) and concurrent/queued batches remain isolated ---
    let (batch_tx, mut batch_rx) = mpsc::channel(2);
    let (b_src, b_sig) = CancelSource::new();
    slot.set(b_sig);
    let batch_adapter = Arc::new(ChannelBatchAskAdapter::new(batch_tx, slot.clone()));
    let questions = vec![
        sample_question("b1"),
        sample_question("b2"),
        sample_question("b3"),
    ];
    let ba1 = Arc::clone(&batch_adapter);
    let qs1 = questions.clone();
    let h1 = tokio::spawn(async move { ba1.ask(&qs1).await });
    let held_batch1 = batch_rx.recv().await.unwrap();

    // Queue a second batch concurrently before first finishes to verify per-batch progress isolation.
    let (b2_src, b2_sig) = CancelSource::new();
    slot.set(b2_sig);
    let ba2 = Arc::clone(&batch_adapter);
    let qs2 = vec![sample_question("c1"), sample_question("c2")];
    let h2 = tokio::spawn(async move { ba2.ask(&qs2).await });
    let held_batch2 = batch_rx.recv().await.unwrap();

    held_batch1.progress.push_answer(AskAnswer {
        chosen_ids: vec!["opt-a".into()],
        free_text: "first".into(),
        cancelled: false,
    });
    held_batch2.progress.push_answer(AskAnswer {
        chosen_ids: vec!["opt-b".into()],
        free_text: "second-batch-q1".into(),
        cancelled: false,
    });

    b_src.cancel();
    let answers1 = tokio::time::timeout(Duration::from_millis(500), h1)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(answers1.len(), 3);
    assert!(!answers1[0].cancelled);
    assert_eq!(answers1[0].free_text, "first");
    assert!(answers1[1].cancelled);
    assert!(answers1[2].cancelled);

    // Cancelling batch 1 must NOT wipe batch 2's recorded progress!
    b2_src.cancel();
    let answers2 = tokio::time::timeout(Duration::from_millis(500), h2)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(answers2.len(), 2);
    assert!(!answers2[0].cancelled);
    assert_eq!(answers2[0].free_text, "second-batch-q1");
    assert!(answers2[1].cancelled);

    // --- D. Per-turn Esc cancellation drains stream + calls wait_idle and keeps loop accepting input ---
    let agent = StubAgent::new();
    let (event_tx, event_rx) = mpsc::channel(8);
    let (turn_src, turn_sig) = CancelSource::new();
    let (term_tx, term_rx) = mpsc::channel(16);
    let (_ext_src, ext_sig) = CancelSource::new();

    // Producer waits for turn cancel, emits terminal event, then closes stream.
    let producer = tokio::spawn(async move {
        turn_sig.cancelled().await;
        let _ = event_tx
            .send(Event::AgentEnd {
                turns: 1,
                usage: Usage::default(),
                tool_calls: 0,
            })
            .await;
    });

    // Send Esc to cancel current turn, then after stream ends send 'a' and 'q' to verify
    // the loop remains interactive until explicit quit.
    tokio::spawn(async move {
        let _ = term_tx
            .send(TerminalInput::Key(KeyEvent::from(KeyCode::Esc)))
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = term_tx
            .send(TerminalInput::Key(KeyEvent::from(KeyCode::Char('a'))))
            .await;
        let _ = term_tx
            .send(TerminalInput::Key(KeyEvent::from(KeyCode::Char('q'))))
            .await;
    });

    let mut terminal = InlineTerminal::from_backend(TestBackend::new(80, 12), 2).unwrap();
    let mut model = TurnCancelLoopModel {
        stream_ended: false,
        keys_after_end: Vec::new(),
    };
    let mut channels = LoopChannels::minimal(ext_sig);
    channels.terminal_rx = Some(term_rx);

    run_event_loop(
        &mut terminal,
        &mut model,
        Some(&agent),
        Some(ActiveTurn {
            events: event_rx,
            cancel: turn_src,
        }),
        channels,
    )
    .await
    .unwrap();
    producer.await.unwrap();
    assert!(model.stream_ended);
    assert_eq!(model.keys_after_end, vec!['a']);
    assert_eq!(agent.cancel_calls.load(Ordering::SeqCst), 1);
    assert_eq!(agent.wait_idle_calls.load(Ordering::SeqCst), 1);

    // --- E. Full-queue (128 items) input reader shutdown finishes well within 1s ---
    let (flood_rx, reader) =
        InputReaderHandle::spawn(FloodingInputSource, Duration::from_millis(5));
    // Wait for the reader thread to fill the 128-capacity queue and block in blocking_send.
    let fill_deadline = Instant::now() + Duration::from_millis(500);
    while flood_rx.len() < TERMINAL_EVENT_CHANNEL_CAPACITY && Instant::now() < fill_deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(flood_rx.len(), TERMINAL_EVENT_CHANNEL_CAPACITY);

    let (full_ext_src, full_ext_sig) = CancelSource::new();
    let mut flood_channels = LoopChannels::minimal(full_ext_sig);
    flood_channels.terminal_rx = Some(flood_rx);
    flood_channels.input_reader = Some(reader);
    full_ext_src.cancel();

    let mut terminal2 = InlineTerminal::from_backend(TestBackend::new(80, 12), 2).unwrap();
    let mut model2 = TurnCancelLoopModel {
        stream_ended: true,
        keys_after_end: Vec::new(),
    };
    let started = Instant::now();
    tokio::time::timeout(
        Duration::from_secs(1),
        run_event_loop(&mut terminal2, &mut model2, None, None, flood_channels),
    )
    .await
    .expect("full-queue shutdown must finish within 1s")
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));

    // --- F. Whole-loop shutdown drops approval_rx BEFORE draining active_turn.events so a
    //        tool blocked on approval wakes up by channel disconnect without deadlocking ---
    let (shut_approval_tx, shut_approval_rx) = mpsc::channel(1);
    let (_unrelated_src, unrelated_sig) = CancelSource::new();
    let shut_adapter = Arc::new(ChannelApprovalAdapter::new(
        shut_approval_tx,
        TurnCancelSlot::new(unrelated_sig),
    ));
    let (shut_ev_tx, shut_ev_rx) = mpsc::channel(4);
    let (shut_turn_src, _shut_turn_sig) = CancelSource::new();
    let (shut_ext_src, shut_ext_sig) = CancelSource::new();

    let req_shut = req.clone();
    let tool_task = tokio::spawn(async move {
        let decision = shut_adapter.approve(&req_shut).await.unwrap();
        assert!(matches!(decision, ApprovalDecision::Deny { .. }));
        drop(shut_ev_tx);
    });
    shut_ext_src.cancel();
    let mut shut_channels = LoopChannels::minimal(shut_ext_sig);
    shut_channels.approval_rx = Some(shut_approval_rx);
    let mut terminal3 = InlineTerminal::from_backend(TestBackend::new(80, 12), 2).unwrap();
    let mut model3 = TurnCancelLoopModel {
        stream_ended: false,
        keys_after_end: Vec::new(),
    };
    tokio::time::timeout(
        Duration::from_secs(1),
        run_event_loop(
            &mut terminal3,
            &mut model3,
            None,
            Some(ActiveTurn {
                events: shut_ev_rx,
                cancel: shut_turn_src,
            }),
            shut_channels,
        ),
    )
    .await
    .expect("shutdown must drop approval_rx before draining turn events")
    .unwrap();
    tool_task.await.unwrap();
}

// ---------------------------------------------------------------------------
// 4. Backpressure + periodic ticks + M4 wake stub + spawn_blocking effect
// ---------------------------------------------------------------------------

struct BackpressureModel {
    deltas: usize,
    saw_end: bool,
    stream_ended: bool,
    ticks: usize,
    m4_wakes: Vec<M4WakeEvent>,
    blocking_results: Vec<String>,
}

impl BackpressureModel {
    fn maybe_quit(&self) -> Vec<CoreEffect> {
        if self.stream_ended
            && self.saw_end
            && self.ticks >= 1
            && !self.m4_wakes.is_empty()
            && !self.blocking_results.is_empty()
        {
            vec![CoreEffect::Quit]
        } else {
            Vec::new()
        }
    }
}

impl AppModel for BackpressureModel {
    type Msg = CoreMsg;
    type Effect = CoreEffect;

    fn update(&mut self, msg: CoreMsg) -> Vec<CoreEffect> {
        match msg {
            CoreMsg::AgentEvent(Event::MessageDelta { .. }) => {
                self.deltas += 1;
                if self.deltas == 1 {
                    return vec![CoreEffect::RunBlocking {
                        tag: "scan",
                        work: Box::new(|| "scan-ok".into()),
                    }];
                }
                Vec::new()
            }
            CoreMsg::AgentEvent(Event::AgentEnd { .. }) => {
                self.saw_end = true;
                self.maybe_quit()
            }
            CoreMsg::StatusBarTick => {
                self.ticks += 1;
                self.maybe_quit()
            }
            CoreMsg::M4Wake(ev) => {
                self.m4_wakes.push(ev);
                self.maybe_quit()
            }
            CoreMsg::EffectCompleted { tag, payload } => {
                self.blocking_results.push(format!("{tag}:{payload}"));
                self.maybe_quit()
            }
            CoreMsg::StreamEnded => {
                self.stream_ended = true;
                self.maybe_quit()
            }
            CoreMsg::ExternalCancel => vec![CoreEffect::Quit],
            _ => Vec::new(),
        }
    }

    fn desired_height(&self, _width: u16, max_height: u16) -> u16 {
        2.min(max_height)
    }

    fn render(&self, frame: &mut Frame<'_>) {
        frame.render_widget(
            Paragraph::new(format!(
                "deltas={} wakes={}",
                self.deltas,
                self.m4_wakes.len()
            )),
            frame.area(),
        );
    }
}

#[tokio::test]
async fn select_loop_backpressure_and_m4_wake_stub() {
    let (event_tx, event_rx) = mpsc::channel(8);
    let (m4_tx, m4_rx) = mpsc::channel(4);
    let (turn_src, _turn_sig) = CancelSource::new();
    let (_ext_src, ext_sig) = CancelSource::new();

    tokio::spawn(async move {
        for i in 0..200 {
            let _ = event_tx
                .send(Event::MessageDelta {
                    delta: format!("{i}"),
                    reasoning: false,
                })
                .await;
        }
        let _ = m4_tx
            .send(M4WakeEvent {
                source: "subagent".into(),
                summary: "worker done".into(),
            })
            .await;
        drop(m4_tx);
        let _ = event_tx
            .send(Event::AgentEnd {
                turns: 1,
                usage: Usage::default(),
                tool_calls: 0,
            })
            .await;
    });

    let mut terminal = InlineTerminal::from_backend(TestBackend::new(80, 10), 2).unwrap();
    let mut model = BackpressureModel {
        deltas: 0,
        saw_end: false,
        stream_ended: false,
        ticks: 0,
        m4_wakes: Vec::new(),
        blocking_results: Vec::new(),
    };
    let mut channels = LoopChannels::minimal(ext_sig);
    channels.m4_wake_rx = Some(m4_rx);
    channels.status_bar_period = Duration::from_millis(10);

    tokio::time::timeout(
        Duration::from_secs(2),
        run_event_loop(
            &mut terminal,
            &mut model,
            None,
            Some(ActiveTurn {
                events: event_rx,
                cancel: turn_src,
            }),
            channels,
        ),
    )
    .await
    .expect("backpressure loop must finish without hanging")
    .unwrap();

    assert_eq!(model.deltas, 200);
    assert!(model.saw_end);
    assert!(model.ticks >= 1);
    assert_eq!(model.m4_wakes.len(), 1);
    assert_eq!(model.m4_wakes[0].source, "subagent");
    assert_eq!(model.blocking_results, vec!["scan:scan-ok".to_owned()]);
}

// ---------------------------------------------------------------------------
// 5. Terminal restoration idempotency, partial-init rollback, concurrent
//    second-signal ordering, and isolated child-process panic hook test.
// ---------------------------------------------------------------------------

struct RecordingOps {
    log: Arc<Mutex<Vec<&'static str>>>,
    fail_bracketed_enable: bool,
    fail_disable_paste: bool,
    restore_enter_barrier: Option<Arc<Barrier>>,
    restore_release_barrier: Option<Arc<Barrier>>,
}

impl RecordingOps {
    fn new(log: Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self {
            log,
            fail_bracketed_enable: false,
            fail_disable_paste: false,
            restore_enter_barrier: None,
            restore_release_barrier: None,
        }
    }
}

impl TerminalOps for RecordingOps {
    fn enable_raw_mode(&self) -> io::Result<()> {
        self.log.lock().unwrap().push("enable_raw_mode");
        Ok(())
    }

    fn enable_bracketed_paste(&self) -> io::Result<()> {
        self.log.lock().unwrap().push("enable_bracketed_paste");
        if self.fail_bracketed_enable {
            return Err(io::Error::other("paste init failed"));
        }
        Ok(())
    }

    fn disable_bracketed_paste(&self) -> io::Result<()> {
        self.log.lock().unwrap().push("disable_bracketed_paste");
        if let Some(b) = &self.restore_enter_barrier {
            b.wait();
        }
        if let Some(b) = &self.restore_release_barrier {
            b.wait();
        }
        if self.fail_disable_paste {
            return Err(io::Error::other("disable paste failed"));
        }
        Ok(())
    }

    fn show_cursor(&self) -> io::Result<()> {
        self.log.lock().unwrap().push("show_cursor");
        Ok(())
    }

    fn disable_raw_mode(&self) -> io::Result<()> {
        self.log.lock().unwrap().push("disable_raw_mode");
        Ok(())
    }

    fn flush(&self) -> io::Result<()> {
        self.log.lock().unwrap().push("flush");
        Ok(())
    }
}

const PANIC_CHILD_ENV: &str = "ARBITRATE_TUI_PANIC_HOOK_CHILD";
const PANIC_LOG_ENV: &str = "ARBITRATE_TUI_PANIC_HOOK_LOG";

struct FileLoggingOps(std::path::PathBuf);

impl FileLoggingOps {
    fn append(&self, label: &str) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)
            .unwrap();
        writeln!(f, "{label}").unwrap();
    }
}

impl TerminalOps for FileLoggingOps {
    fn enable_raw_mode(&self) -> io::Result<()> {
        self.append("enable_raw_mode");
        Ok(())
    }
    fn enable_bracketed_paste(&self) -> io::Result<()> {
        self.append("enable_bracketed_paste");
        Ok(())
    }
    fn disable_bracketed_paste(&self) -> io::Result<()> {
        self.append("disable_bracketed_paste");
        Ok(())
    }
    fn show_cursor(&self) -> io::Result<()> {
        self.append("show_cursor");
        Ok(())
    }
    fn disable_raw_mode(&self) -> io::Result<()> {
        self.append("disable_raw_mode");
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        self.append("flush");
        Ok(())
    }
}

#[test]
fn panic_hook_child_helper() {
    let Some(log_path) = std::env::var_os(PANIC_LOG_ENV) else {
        return;
    };
    if std::env::var_os(PANIC_CHILD_ENV).is_none() {
        return;
    }
    global_coordinator().set_ops(Arc::new(FileLoggingOps(log_path.into())));
    // Installing twice must be idempotent (Once).
    install_panic_hook();
    install_panic_hook();
    let _guard = global_coordinator().enter_raw_mode().unwrap();
    panic!("intentional child panic for terminal restore verification");
}

#[tokio::test]
async fn restore_terminal_best_effort_and_panic_hook_are_idempotent() {
    // 1. Inactive restore is a no-op.
    let log = Arc::new(Mutex::new(Vec::new()));
    let coord = Arc::new(RestoreCoordinator::new(Arc::new(RecordingOps::new(
        Arc::clone(&log),
    ))));
    coord.restore_best_effort();
    assert!(log.lock().unwrap().is_empty());

    // 2. Normal exit + repeated restore is idempotent and runs exact order even when one step fails.
    let mut ops = RecordingOps::new(Arc::clone(&log));
    ops.fail_disable_paste = true;
    coord.set_ops(Arc::new(ops));
    {
        let _guard = coord.enter_raw_mode().unwrap();
    }
    coord.restore_best_effort();
    coord.restore_best_effort();
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "enable_raw_mode",
            "enable_bracketed_paste",
            "disable_bracketed_paste",
            "show_cursor",
            "disable_raw_mode",
            "flush",
        ]
    );

    // 3. Partial init failure (bracketed paste fails after raw mode enabled) still restores!
    log.lock().unwrap().clear();
    let mut partial_ops = RecordingOps::new(Arc::clone(&log));
    partial_ops.fail_bracketed_enable = true;
    coord.set_ops(Arc::new(partial_ops));
    assert!(coord.enter_raw_mode().is_err());
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "enable_raw_mode",
            "enable_bracketed_paste",
            "disable_bracketed_paste",
            "show_cursor",
            "disable_raw_mode",
            "flush",
        ]
    );

    // 3b. Same-thread re-entry during step panic (e.g. panic hook firing before catch_unwind)
    //     must NOT self-deadlock, and all subsequent restore steps must still execute.
    log.lock().unwrap().clear();
    struct ReentrantPanicOps {
        log: Arc<Mutex<Vec<&'static str>>>,
        coord: Arc<RestoreCoordinator>,
    }
    impl TerminalOps for ReentrantPanicOps {
        fn enable_raw_mode(&self) -> io::Result<()> {
            self.log.lock().unwrap().push("enable_raw_mode");
            Ok(())
        }
        fn enable_bracketed_paste(&self) -> io::Result<()> {
            self.log.lock().unwrap().push("enable_bracketed_paste");
            Ok(())
        }
        fn disable_bracketed_paste(&self) -> io::Result<()> {
            self.log.lock().unwrap().push("disable_bracketed_paste");
            self.coord.restore_best_effort();
            panic!("simulated step panic");
        }
        fn show_cursor(&self) -> io::Result<()> {
            self.log.lock().unwrap().push("show_cursor");
            Ok(())
        }
        fn disable_raw_mode(&self) -> io::Result<()> {
            self.log.lock().unwrap().push("disable_raw_mode");
            Ok(())
        }
        fn flush(&self) -> io::Result<()> {
            self.log.lock().unwrap().push("flush");
            Ok(())
        }
    }
    coord.set_ops(Arc::new(ReentrantPanicOps {
        log: Arc::clone(&log),
        coord: Arc::clone(&coord),
    }));
    {
        let _guard = coord.enter_raw_mode().unwrap();
    }
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "enable_raw_mode",
            "enable_bracketed_paste",
            "disable_bracketed_paste",
            "show_cursor",
            "disable_raw_mode",
            "flush",
        ]
    );

    // 4. Two-stage signal coordinator:
    //    - First signal triggers graceful cancel.
    //    - While another thread is mid-way in `Restoring`, second signal MUST wait for
    //      restoration to finish before invoking `force_exit` (force_exit strictly after flush).
    log.lock().unwrap().clear();
    let enter_b = Arc::new(Barrier::new(2));
    let release_b = Arc::new(Barrier::new(2));
    let mut slow_ops = RecordingOps::new(Arc::clone(&log));
    slow_ops.restore_enter_barrier = Some(Arc::clone(&enter_b));
    slow_ops.restore_release_barrier = Some(Arc::clone(&release_b));
    coord.set_ops(Arc::new(slow_ops));
    let guard = coord.enter_raw_mode().unwrap();

    let (sig_tx, sig_rx) = mpsc::channel(4);
    let (graceful_src, graceful_sig) = CancelSource::new();
    let exit_log = Arc::clone(&log);
    let exit_code = Arc::new(Mutex::new(None));
    let exit_code_c = Arc::clone(&exit_code);
    let signal_task = tokio::spawn(run_signal_coordinator(
        sig_rx,
        graceful_src,
        Arc::clone(&coord),
        move |code| {
            exit_log.lock().unwrap().push("force_exit");
            *exit_code_c.lock().unwrap() = Some(code);
        },
    ));

    // First signal -> graceful cancel only.
    sig_tx.send(()).await.unwrap();
    tokio::time::timeout(Duration::from_millis(500), graceful_sig.cancelled())
        .await
        .expect("first signal must cancel graceful token");
    assert!(exit_code.lock().unwrap().is_none());

    // Thread 1 begins normal restore and pauses inside `Restoring`.
    let coord_t1 = Arc::clone(&coord);
    let t1 = std::thread::spawn(move || {
        coord_t1.restore_best_effort();
    });
    enter_b.wait();

    // Second signal arrives while thread 1 is still restoring!
    sig_tx.send(()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        exit_code.lock().unwrap().is_none(),
        "second signal must NOT force-exit while another thread is still restoring"
    );

    // Let thread 1 finish restoring; second signal then observes Restored and calls force_exit.
    release_b.wait();
    t1.join().unwrap();
    signal_task.await.unwrap();
    drop(guard);

    assert_eq!(*exit_code.lock().unwrap(), Some(130));
    let recorded = log.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            "enable_raw_mode",
            "enable_bracketed_paste",
            "disable_bracketed_paste",
            "show_cursor",
            "disable_raw_mode",
            "flush",
            "force_exit",
        ]
    );

    // 5. Real `install_panic_hook()` verified in an isolated Rust child process
    //    without touching the host terminal.
    let tmp_path = std::env::temp_dir().join(format!(
        "arbitrate-tui-panic-hook-{}.log",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp_path);
    let exe = std::env::current_exe().unwrap();
    let output = Command::new(exe)
        .arg("--exact")
        .arg("panic_hook_child_helper")
        .arg("--nocapture")
        .env(PANIC_CHILD_ENV, "1")
        .env(PANIC_LOG_ENV, &tmp_path)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "child panic helper must fail with panic"
    );
    let lines: Vec<String> = std::fs::read_to_string(&tmp_path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let _ = std::fs::remove_file(&tmp_path);
    assert_eq!(
        lines,
        vec![
            "enable_raw_mode",
            "enable_bracketed_paste",
            "disable_bracketed_paste",
            "show_cursor",
            "disable_raw_mode",
            "flush",
        ]
    );
}

#[test]
fn buffer_to_lines_preserves_rendered_cells() {
    let mut harness = TestHarness::new(
        20,
        6,
        2,
        ModalToggleModel {
            rows: 2,
            label: "ok".into(),
        },
    );
    assert!(harness.render());
    let lines = buffer_to_lines(&harness.screen_buffer());
    assert!(lines.iter().any(|l| l.starts_with("ok row-0")));
}
