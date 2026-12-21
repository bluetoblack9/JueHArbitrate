//! Deterministic `TestBackend` harness for state-machine, layout, cell-width,
//! and scrollback assertions without a real TTY.

use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use crate::elm::{AppModel, CoreEffect};
use crate::terminal::InlineTerminal;

/// Deterministic TUI test driver wrapping [`InlineTerminal<TestBackend>`].
pub struct TestHarness<M: AppModel> {
    terminal: InlineTerminal<TestBackend>,
    model: M,
    committed: Vec<Vec<Line<'static>>>,
}

impl<M: AppModel> TestHarness<M> {
    pub fn new(width: u16, height: u16, initial_viewport_height: u16, model: M) -> Self {
        let backend = TestBackend::new(width, height);
        let terminal = InlineTerminal::from_backend(backend, initial_viewport_height)
            .expect("TestBackend is infallible");
        Self {
            terminal,
            model,
            committed: Vec::new(),
        }
    }

    pub fn model(&self) -> &M {
        &self.model
    }

    pub fn model_mut(&mut self) -> &mut M {
        &mut self.model
    }

    pub fn terminal(&self) -> &InlineTerminal<TestBackend> {
        &self.terminal
    }

    pub fn terminal_mut(&mut self) -> &mut InlineTerminal<TestBackend> {
        &mut self.terminal
    }

    /// Feed a message directly into the pure [`AppModel::update`] function and return effects.
    pub fn send(&mut self, msg: M::Msg) -> Vec<M::Effect> {
        self.model.update(msg)
    }

    /// Render the current model state onto the `TestBackend` inline viewport.
    pub fn render(&mut self) -> bool {
        let size = self.terminal.terminal_size().expect("infallible");
        if size.width == 0 || size.height == 0 {
            return false;
        }
        let desired = self.model.desired_height(size.width, size.height);
        let model = &self.model;
        self.terminal
            .draw_frame(desired, |frame| model.render(frame))
            .expect("TestBackend is infallible")
    }

    /// Commit lines via the real `Terminal::insert_before` path and record them for assertions.
    pub fn commit_scrollback(&mut self, lines: Vec<Line<'static>>) {
        if lines.is_empty() {
            return;
        }
        self.terminal
            .commit_scrollback(&lines)
            .expect("TestBackend is infallible");
        self.committed.push(lines);
    }

    /// Resize the backing `TestBackend` (simulating terminal window resize) without re-committing
    /// any scrollback history.
    pub fn resize(&mut self, width: u16, height: u16) {
        self.terminal
            .shared_backend()
            .with_mut(|backend| backend.resize(width, height));
    }

    /// Snapshot the current full `TestBackend` screen buffer.
    pub fn screen_buffer(&self) -> Buffer {
        self.terminal
            .shared_backend()
            .with(|backend| backend.buffer().clone())
    }

    /// Snapshot the `TestBackend` native scrollback buffer populated by `insert_before` scrolling.
    pub fn backend_scrollback_buffer(&self) -> Buffer {
        self.terminal
            .shared_backend()
            .with(|backend| backend.scrollback().clone())
    }

    /// Return all lines committed via [`Self::commit_scrollback`] (in commit order).
    pub fn committed_scrollback(&self) -> &[Vec<Line<'static>>] {
        &self.committed
    }

    /// Return all flattened committed lines as plain strings (trimmed right).
    pub fn committed_lines_text(&self) -> Vec<String> {
        self.committed
            .iter()
            .flat_map(|chunk| chunk.iter())
            .map(line_to_plain_string)
            .collect()
    }

    /// Render the current `TestBackend` screen buffer as newline-separated rows.
    pub fn render_to_string(&self) -> String {
        buffer_to_string(&self.screen_buffer())
    }

    /// Render the combined history (`scrollback()` + visible `buffer()`) from `TestBackend`.
    pub fn full_backend_text(&self) -> String {
        let mut lines = buffer_to_lines(&self.backend_scrollback_buffer());
        lines.extend(buffer_to_lines(&self.screen_buffer()));
        lines.join("\n")
    }

    /// Assert that every rendered row in the current screen buffer has display width `<= width`
    /// according to `unicode-width`, and that no wide character straddles past the right edge.
    #[track_caller]
    pub fn assert_no_line_overflow(&self) {
        let buf = self.screen_buffer();
        let width = usize::from(buf.area.width);
        for (row_idx, row_text) in buffer_to_lines(&buf).iter().enumerate() {
            let trimmed = row_text.trim_end();
            let display_w = UnicodeWidthStr::width(trimmed);
            assert!(
                display_w <= width,
                "row {row_idx} overflowed width {width}: display_width={display_w}, text={trimmed:?}"
            );
        }
    }
}

impl<M> TestHarness<M>
where
    M: AppModel<Effect = CoreEffect>,
{
    /// Drain a batch of [`CoreEffect`] values synchronously in tests, applying scrollback
    /// commits directly to the `TestBackend` and running custom hooks for other effects.
    pub fn drain_effects(
        &mut self,
        effects: Vec<CoreEffect>,
        mut on_effect: impl FnMut(&CoreEffect),
    ) -> bool {
        let mut quit = false;
        for effect in effects {
            on_effect(&effect);
            match effect {
                CoreEffect::CommitScrollback(lines) => self.commit_scrollback(lines),
                CoreEffect::CancelActiveTurn => {}
                CoreEffect::RunBlocking { work, .. } => {
                    let _ = work();
                }
                CoreEffect::Quit => {
                    quit = true;
                }
            }
        }
        quit
    }
}

pub fn line_to_plain_string(line: &Line<'_>) -> String {
    let mut out = String::new();
    for span in &line.spans {
        out.push_str(span.content.as_ref());
    }
    out
}

pub fn buffer_to_lines(buf: &Buffer) -> Vec<String> {
    let width = usize::from(buf.area.width);
    let height = usize::from(buf.area.height);
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let mut rows = Vec::with_capacity(height);
    for y in 0..buf.area.height {
        let mut row = String::with_capacity(width);
        let mut skip: usize = 0;
        for x in 0..buf.area.width {
            let cell = &buf[(x + buf.area.x, y + buf.area.y)];
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let sym = cell.symbol();
            let w = UnicodeWidthStr::width(sym);
            row.push_str(sym);
            if w > 1 {
                skip = w - 1;
            }
        }
        rows.push(row);
    }
    rows
}

pub fn buffer_to_string(buf: &Buffer) -> String {
    buffer_to_lines(buf).join("\n")
}

/// Run the regular entry point with a scripted reader and no operating-system terminal.
/// A line of the form `@key x` sends one character key without submitting text.
/// The `@scrollback` directive appends terminal history and visible rows on exit.
pub async fn run_script(
    start: crate::model::Startup,
    mut runtime: crate::run::Runtime,
    channels: crate::loop_driver::LoopChannels,
    script: Vec<String>,
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> std::io::Result<()> {
    use crate::loop_driver::{BlockingInputSource, InputPoll, TerminalInput};
    use crossterm::event::{KeyCode, KeyEvent};
    struct Script {
        queue: std::collections::VecDeque<TerminalInput>,
        ready: std::sync::mpsc::Receiver<()>,
        waiting: bool,
    }
    impl BlockingInputSource for Script {
        fn poll_next(&mut self, timeout: std::time::Duration) -> InputPoll {
            if self.waiting {
                match self.ready.recv_timeout(timeout) {
                    Ok(()) => self.waiting = false,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return InputPoll::Timeout,
                    Err(_) => return InputPoll::Closed,
                }
            }
            let Some(event) = self.queue.pop_front() else {
                return InputPoll::Closed;
            };
            self.waiting = matches!(&event, TerminalInput::Key(_));
            InputPoll::Ready(event)
        }
    }
    let mut events = std::collections::VecDeque::new();
    let mut capture_scrollback = false;
    for line in script {
        if line == "@scrollback" {
            capture_scrollback = true;
            continue;
        }
        if let Some(key) = line.strip_prefix("@key ")
            && let [key] = key.as_bytes()
            && key.is_ascii_graphic()
        {
            events.push_back(TerminalInput::Key(KeyEvent::from(KeyCode::Char(
                char::from(*key),
            ))));
            continue;
        }
        if !line.is_empty() {
            events.push_back(TerminalInput::Paste(line))
        }
        events.push_back(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)));
    }
    let theme = start.theme.unwrap_or(crate::markdown::ThemeKind::Dark);
    let (tx, ready) = std::sync::mpsc::channel();
    runtime.input_ack = Some(tx);
    let mut backend = None;
    crate::run::run_with(
        start,
        runtime,
        channels,
        Script {
            queue: events,
            ready,
            waiting: false,
        },
        move || (theme, vec![]),
        || 80,
        || {
            let terminal =
                InlineTerminal::from_backend(TestBackend::new(80, 24), 1).expect("TestBackend");
            if capture_scrollback {
                backend = Some(terminal.shared_backend().clone());
            }
            Ok(terminal)
        },
        out,
        err,
    )
    .await?;
    if let Some(backend) = backend {
        backend.with(|backend| {
            let rows = buffer_to_lines(backend.scrollback())
                .into_iter()
                .chain(buffer_to_lines(backend.buffer()));
            for row in rows {
                writeln!(out, "{}", row.trim_end())?;
            }
            Ok::<(), std::io::Error>(())
        })?;
    }
    Ok(())
}
