//! Runnable Spike prototype verifying `Viewport::Inline`, `insert_before`,
//! dynamic height growth/shrink, streaming chunk commits, and two-stage signal exit.
//!
//! Run offline smoke check (used by CI & musl verification):
//!   `cargo run --locked -p arbitrate-tui --example inline_spike -- --smoke`

use std::io;
use std::sync::Arc;
use std::time::Duration;

use arbitrate_tools::cancel::CancelSource;
use arbitrate_tui::elm::{AppModel, CoreEffect, CoreMsg};
use arbitrate_tui::loop_driver::{
    CrosstermInputSource, InputReaderHandle, LoopChannels, run_event_loop, run_signal_coordinator,
};
use arbitrate_tui::markdown::{ThemeKind, line_display_width, render_markdown, unclosed_fence};
use arbitrate_tui::terminal::{
    InlineTerminal, LiveStreamChunker, global_coordinator, install_panic_hook,
};
use arbitrate_tui::test_driver::TestHarness;
use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::Frame;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use tokio::sync::mpsc;

struct SpikeApp {
    input: String,
    menu_open: bool,
    chunker: LiveStreamChunker,
    status: String,
}

impl SpikeApp {
    fn new() -> Self {
        Self {
            input: String::new(),
            menu_open: false,
            chunker: LiveStreamChunker::new(),
            status: "inline_spike ready (Esc/Ctrl+C quits, Tab toggles menu)".into(),
        }
    }

    fn render_plain(src: &str) -> Vec<Line<'static>> {
        src.lines().map(|l| Line::from(l.to_owned())).collect()
    }
}

impl AppModel for SpikeApp {
    type Msg = CoreMsg;
    type Effect = CoreEffect;

    fn update(&mut self, msg: Self::Msg) -> Vec<Self::Effect> {
        match msg {
            CoreMsg::ExternalCancel => vec![CoreEffect::Quit],
            CoreMsg::Key(key) => {
                if key.code == KeyCode::Esc
                    || (key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL))
                {
                    return vec![CoreEffect::Quit];
                }
                match key.code {
                    KeyCode::Tab => {
                        self.menu_open = !self.menu_open;
                        Vec::new()
                    }
                    KeyCode::Enter => {
                        let submitted = std::mem::take(&mut self.input);
                        if submitted.is_empty() {
                            return Vec::new();
                        }
                        let mut effects = Vec::new();
                        effects.push(CoreEffect::CommitScrollback(vec![Line::from(format!(
                            "> {submitted}"
                        ))]));
                        if let Some(chunk) = self.chunker.push_delta(
                            &format!("echo: {submitted}\n"),
                            8,
                            Self::render_plain,
                            unclosed_fence,
                        ) {
                            effects.push(CoreEffect::CommitScrollback(chunk));
                        }
                        if let Some(tail) = self.chunker.finish(Self::render_plain) {
                            effects.push(CoreEffect::CommitScrollback(tail));
                        }
                        effects
                    }
                    KeyCode::Backspace => {
                        self.input.pop();
                        Vec::new()
                    }
                    KeyCode::Char(c) => {
                        self.input.push(c);
                        Vec::new()
                    }
                    _ => Vec::new(),
                }
            }
            CoreMsg::Paste(text) => {
                self.input.push_str(&text);
                Vec::new()
            }
            CoreMsg::BackgroundNotice(note) => {
                self.status = note;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn desired_height(&self, _width: u16, max_height: u16) -> u16 {
        let base = if self.menu_open { 6 } else { 2 };
        base.min(max_height.max(1))
    }

    fn render(&self, frame: &mut Frame<'_>) {
        let mut lines = Vec::new();
        if self.menu_open {
            lines.push(Line::from("menu: /help  /compact  /branch  /new"));
            lines.push(Line::from("  [1] inline viewport grow/shrink"));
            lines.push(Line::from("  [2] insert_before scrollback"));
            lines.push(Line::from("  [3] two-stage signal restore"));
        }
        lines.push(Line::from(format!("> {}", self.input)));
        lines.push(Line::from(self.status.clone()));
        frame.render_widget(Paragraph::new(lines), frame.area());
    }
}

fn run_smoke() {
    let mut harness = TestHarness::new(80, 24, 2, SpikeApp::new());
    harness.render();
    assert_eq!(harness.terminal().viewport_height(), 2);

    // Grow viewport with menu, render, then shrink back.
    harness.send(CoreMsg::Key(crossterm::event::KeyEvent::from(KeyCode::Tab)));
    harness.render();
    assert_eq!(harness.terminal().viewport_height(), 6);
    harness.assert_no_line_overflow();

    harness.send(CoreMsg::Key(crossterm::event::KeyEvent::from(KeyCode::Tab)));
    harness.render();
    assert_eq!(harness.terminal().viewport_height(), 2);
    harness.assert_no_line_overflow();

    // Exercise real Markdown + pure-Rust highlighting + unclosed_fence + insert_before.
    let md_sample = "# Heading\n\n> Quoted note\n\n```rust\nfn main() { let n = 42; // ok }\n```\n\n```diff\n@@ -1 +1 @@\n-old\n+new\n```\n";
    let md_lines = render_markdown(md_sample, 80, ThemeKind::Dark);
    assert!(!md_lines.is_empty());
    assert!(md_lines.iter().all(|l| line_display_width(l) <= 80));
    harness.commit_scrollback(md_lines);

    // Exercise streaming chunk commit via insert_before on TestBackend.
    let mut chunker = LiveStreamChunker::new();
    let mut committed_total = 0usize;
    for idx in 0..16 {
        if let Some(lines) = chunker.push_delta(
            &format!("stream line {idx}\n"),
            6,
            |s| render_markdown(s, 80, ThemeKind::Dark),
            unclosed_fence,
        ) {
            committed_total += lines.len();
            harness.commit_scrollback(lines);
        }
    }
    if let Some(tail) = chunker.finish(|s| render_markdown(s, 80, ThemeKind::Dark)) {
        committed_total += tail.len();
        harness.commit_scrollback(tail);
    }
    assert!(committed_total > 0);
    harness.render();
    harness.assert_no_line_overflow();
    println!("inline_spike: smoke ok (committed={committed_total})");
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    if std::env::args().any(|arg| arg == "--smoke") {
        run_smoke();
        return Ok(());
    }

    install_panic_hook();
    let mut terminal = InlineTerminal::enter_stdout(2)?;
    let (cancel_source, cancel_signal) = CancelSource::new();
    let (sig_tx, sig_rx) = mpsc::channel::<()>(4);

    // Forward OS signals on normal Rust tasks (never inside raw POSIX sigaction).
    let ctrl_c_tx = sig_tx.clone();
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            if ctrl_c_tx.send(()).await.is_err() {
                break;
            }
        }
    });
    #[cfg(unix)]
    {
        let term_tx = sig_tx;
        tokio::spawn(async move {
            if let Ok(mut sigterm) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                while sigterm.recv().await.is_some() {
                    if term_tx.send(()).await.is_err() {
                        break;
                    }
                }
            }
        });
    }
    #[cfg(not(unix))]
    drop(sig_tx);

    let coordinator = Arc::clone(global_coordinator());
    let signal_task = tokio::spawn(run_signal_coordinator(
        sig_rx,
        cancel_source,
        coordinator,
        |code| std::process::exit(code),
    ));

    let (terminal_rx, reader) =
        InputReaderHandle::spawn(CrosstermInputSource, Duration::from_millis(25));
    let mut channels = LoopChannels::minimal(cancel_signal);
    channels.terminal_rx = Some(terminal_rx);
    channels.input_reader = Some(reader);

    let mut app = SpikeApp::new();
    let result = run_event_loop(&mut terminal, &mut app, None, None, channels).await;
    signal_task.abort();
    result
}
