//! Inline terminal wrapper (`Viewport::Inline` + `insert_before`), re-entrant
//! terminal restoration, idempotent panic hook, and live-stream chunking.
//!
//! Safety invariant: [`restore_terminal_best_effort`] may ONLY be called from normal
//! Rust threads (normal exit, `Drop`, panic hook, `tokio::signal` task thread).
//! It MUST NEVER be registered inside a raw POSIX `sigaction` C signal handler.

use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, Once, OnceLock, RwLock};

use crossterm::cursor::Show;
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Rect, Size};
use ratatui::text::Line;
use ratatui::widgets::Widget;
use ratatui::{Frame, Terminal, TerminalOptions, Viewport};

/// Injectable terminal control surface so tests can verify raw-mode setup,
/// partial-init rollback, restore ordering, and signal force-exit without
/// mutating the host terminal.
pub trait TerminalOps: Send + Sync {
    fn enable_raw_mode(&self) -> io::Result<()>;
    fn enable_bracketed_paste(&self) -> io::Result<()>;
    fn disable_bracketed_paste(&self) -> io::Result<()>;
    fn show_cursor(&self) -> io::Result<()>;
    fn disable_raw_mode(&self) -> io::Result<()>;
    fn flush(&self) -> io::Result<()>;
}

/// Real crossterm terminal operations. Never enters alternate screen or enables mouse capture.
#[derive(Debug, Default)]
pub struct RealTerminalOps;

impl TerminalOps for RealTerminalOps {
    fn enable_raw_mode(&self) -> io::Result<()> {
        enable_raw_mode()
    }

    fn enable_bracketed_paste(&self) -> io::Result<()> {
        execute!(io::stdout(), EnableBracketedPaste)
    }

    fn disable_bracketed_paste(&self) -> io::Result<()> {
        execute!(io::stdout(), DisableBracketedPaste)
    }

    fn show_cursor(&self) -> io::Result<()> {
        execute!(io::stdout(), Show)
    }

    fn disable_raw_mode(&self) -> io::Result<()> {
        disable_raw_mode()
    }

    fn flush(&self) -> io::Result<()> {
        io::stdout().flush()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestorePhase {
    Inactive,
    Active,
    Restoring(std::thread::ThreadId),
    Restored,
}

/// Re-entrant coordinator distinguishing inactive, active, in-progress restoration,
/// and completed restoration.
pub struct RestoreCoordinator {
    state: Mutex<RestorePhase>,
    done: Condvar,
    ops: RwLock<Arc<dyn TerminalOps>>,
}

impl RestoreCoordinator {
    pub fn new(ops: Arc<dyn TerminalOps>) -> Self {
        Self {
            state: Mutex::new(RestorePhase::Inactive),
            done: Condvar::new(),
            ops: RwLock::new(ops),
        }
    }

    /// Replace the backing [`TerminalOps`] and reset state to `Inactive`.
    /// Intended for isolated tests that must not touch the host terminal.
    pub fn set_ops(&self, ops: Arc<dyn TerminalOps>) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while matches!(*guard, RestorePhase::Restoring(_)) {
            guard = self.done.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        *self.ops.write().unwrap_or_else(|e| e.into_inner()) = ops;
        *guard = RestorePhase::Inactive;
        self.done.notify_all();
    }

    /// Enter raw mode, immediately arm the restoration guard, then enable bracketed paste.
    /// If bracketed paste fails, dropping the guard automatically restores raw mode.
    pub fn enter_raw_mode(self: &Arc<Self>) -> io::Result<RawModeGuard> {
        let ops = self.ops.read().unwrap_or_else(|e| e.into_inner()).clone();
        ops.enable_raw_mode()?;
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            while matches!(*guard, RestorePhase::Restoring(_)) {
                guard = self.done.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            *guard = RestorePhase::Active;
        }
        let guard = RawModeGuard {
            coordinator: Arc::clone(self),
        };
        ops.enable_bracketed_paste()?;
        Ok(guard)
    }

    /// Best-effort, idempotent, non-panicking terminal restore.
    ///
    /// Executes in strict order:
    /// 1. disable bracketed paste
    /// 2. show cursor
    /// 3. disable raw mode
    /// 4. flush
    ///
    /// If another thread is currently restoring, this call waits until that restoration
    /// finishes so a second signal cannot exit while restoration is still in progress.
    /// Same-thread re-entry (e.g., if a step panics and invokes the installed panic hook
    /// before `catch_unwind` catches it) returns immediately without deadlocking.
    pub fn restore_best_effort(&self) {
        let me = std::thread::current().id();
        let ops = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match *guard {
                    RestorePhase::Inactive | RestorePhase::Restored => return,
                    RestorePhase::Restoring(owner) if owner == me => return,
                    RestorePhase::Restoring(_) => {
                        guard = self.done.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                    RestorePhase::Active => {
                        *guard = RestorePhase::Restoring(me);
                        break;
                    }
                }
            }
            self.ops.read().unwrap_or_else(|e| e.into_inner()).clone()
        };

        struct FinishGuard<'a>(&'a RestoreCoordinator);
        impl Drop for FinishGuard<'_> {
            fn drop(&mut self) {
                let mut guard = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
                *guard = RestorePhase::Restored;
                self.0.done.notify_all();
            }
        }
        let _finish = FinishGuard(self);

        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _ = ops.disable_bracketed_paste();
        }));
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _ = ops.show_cursor();
        }));
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _ = ops.disable_raw_mode();
        }));
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _ = ops.flush();
        }));
    }
}

/// Scope guard that restores the terminal when dropped.
pub struct RawModeGuard {
    coordinator: Arc<RestoreCoordinator>,
}

impl RawModeGuard {
    pub fn restore_now(self) {
        self.coordinator.restore_best_effort();
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        self.coordinator.restore_best_effort();
    }
}

static GLOBAL_COORDINATOR: OnceLock<Arc<RestoreCoordinator>> = OnceLock::new();
static PANIC_HOOK_ONCE: Once = Once::new();

pub fn global_coordinator() -> &'static Arc<RestoreCoordinator> {
    GLOBAL_COORDINATOR.get_or_init(|| Arc::new(RestoreCoordinator::new(Arc::new(RealTerminalOps))))
}

/// Restore the global terminal state idempotently without panicking.
///
/// Must only be invoked from normal Rust threads (normal exit, `Drop`, panic hook,
/// `tokio::signal` task). Never call from a raw POSIX `sigaction` signal handler.
pub fn restore_terminal_best_effort() {
    global_coordinator().restore_best_effort();
}

/// Idempotently install a panic hook that runs [`restore_terminal_best_effort`]
/// before delegating to the previously installed panic hook.
pub fn install_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal_best_effort();
            prev(info);
        }));
    });
}

/// Shared interior-mutable backend wrapper allowing dynamic `Viewport::Inline` resizing
/// without losing backend ownership or scrollback state.
#[derive(Debug)]
pub struct SharedBackend<B>(Arc<Mutex<B>>);

impl<B> Clone for SharedBackend<B> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<B> SharedBackend<B> {
    pub fn new(backend: B) -> Self {
        Self(Arc::new(Mutex::new(backend)))
    }

    pub fn with<R>(&self, f: impl FnOnce(&B) -> R) -> R {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    pub fn with_mut<R>(&self, f: impl FnOnce(&mut B) -> R) -> R {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }
}

impl<B: Backend> Backend for SharedBackend<B> {
    type Error = B::Error;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.with_mut(|b| b.draw(content))
    }

    fn append_lines(&mut self, n: u16) -> Result<(), Self::Error> {
        self.with_mut(|b| b.append_lines(n))
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.with_mut(Backend::hide_cursor)
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.with_mut(Backend::show_cursor)
    }

    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        self.with_mut(Backend::get_cursor_position)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        self.with_mut(|b| b.set_cursor_position(position))
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.with_mut(Backend::clear)
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        self.with_mut(|b| b.clear_region(clear_type))
    }

    fn size(&self) -> Result<Size, Self::Error> {
        self.with(Backend::size)
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.with_mut(Backend::window_size)
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.with_mut(Backend::flush)
    }
}

/// Inline Ratatui terminal wrapper with dynamic viewport growth/shrink and scrollback commits.
/// Never enters alternate screen and never enables mouse capture.
pub struct InlineTerminal<B: Backend> {
    backend: SharedBackend<B>,
    terminal: Terminal<SharedBackend<B>>,
    viewport_height: u16,
    last_size: Size,
    raw_guard: Option<RawModeGuard>,
}

impl InlineTerminal<CrosstermBackend<io::Stdout>> {
    /// Enter raw mode + bracketed paste on stdout and create an inline terminal.
    pub fn enter_stdout(initial_height: u16) -> io::Result<Self> {
        install_panic_hook();
        let guard = global_coordinator().enter_raw_mode()?;
        let backend = CrosstermBackend::new(io::stdout());
        let mut inline = Self::from_backend(backend, initial_height)?;
        inline.raw_guard = Some(guard);
        Ok(inline)
    }
}

impl<B: Backend> InlineTerminal<B> {
    /// Create an inline terminal around any [`Backend`] (including `TestBackend`).
    pub fn from_backend(backend: B, initial_height: u16) -> Result<Self, B::Error> {
        let shared = SharedBackend::new(backend);
        let size = shared.size()?;
        let effective_height = clamp_viewport_height(initial_height, size.height);
        let terminal = Terminal::with_options(
            shared.clone(),
            TerminalOptions {
                viewport: Viewport::Inline(effective_height),
            },
        )?;
        Ok(Self {
            backend: shared,
            terminal,
            viewport_height: effective_height,
            last_size: size,
            raw_guard: None,
        })
    }

    /// Attach a [`RawModeGuard`] when constructed with an injectable [`RestoreCoordinator`].
    pub fn with_raw_guard(mut self, guard: RawModeGuard) -> Self {
        self.raw_guard = Some(guard);
        self
    }

    pub fn shared_backend(&self) -> &SharedBackend<B> {
        &self.backend
    }

    pub fn viewport_height(&self) -> u16 {
        self.viewport_height
    }

    pub fn terminal_size(&self) -> Result<Size, B::Error> {
        self.backend.size()
    }

    /// Flush committed lines into native scrollback immediately above the inline viewport.
    pub fn commit_scrollback(&mut self, lines: &[Line<'_>]) -> Result<(), B::Error> {
        self.try_commit(self.backend.size()?.width, lines)
            .map(|_| ())
    }

    /// Acknowledge a logical block only after the backend accepts it. The
    /// caller retains its source for reflow if the measured width is stale.
    pub fn try_commit(&mut self, width: u16, lines: &[Line<'_>]) -> Result<bool, B::Error> {
        let size = self.backend.size()?;
        if size.width == 0 || size.height == 0 || width != size.width {
            return Ok(false);
        }
        self.sync_terminal_size(size)?;
        for batch in lines.chunks(usize::from(u16::MAX / width)) {
            self.terminal.insert_before(batch.len() as u16, |buf| {
                for (row, line) in batch.iter().enumerate() {
                    line.render(Rect::new(0, row as u16, buf.area.width, 1), buf);
                }
            })?;
        }
        Ok(true)
    }

    pub fn clear_visible(&mut self) -> Result<(), B::Error> {
        self.backend.clear()?;
        self.terminal.clear()
    }

    /// Draw a single frame after adjusting the inline viewport to `desired_height`.
    ///
    /// - When terminal width or height is zero, drawing pauses cleanly (no panic).
    /// - `desired_height` is clamped to `1..=term_height` without padding trailing blank rows.
    /// - Shrinking clears residual rows from the previous taller frame.
    /// - Terminal resize never re-commits scrollback history.
    pub fn draw_frame<F>(&mut self, desired_height: u16, render: F) -> Result<bool, B::Error>
    where
        F: FnOnce(&mut Frame<'_>),
    {
        let size = self.backend.size()?;
        if size.width == 0 || size.height == 0 {
            self.last_size = size;
            return Ok(false);
        }
        self.sync_terminal_size(size)?;
        let target_height = clamp_viewport_height(desired_height, size.height);
        if target_height != self.viewport_height {
            self.recreate_inline_viewport(target_height)?;
        }
        self.terminal.draw(render)?;
        Ok(true)
    }

    fn sync_terminal_size(&mut self, size: Size) -> Result<(), B::Error> {
        if size != self.last_size {
            self.last_size = size;
            self.terminal
                .resize(Rect::new(0, 0, size.width, size.height))?;
            self.viewport_height = self.terminal.get_frame().area().height;
        }
        Ok(())
    }

    fn recreate_inline_viewport(&mut self, target_height: u16) -> Result<(), B::Error> {
        // Record the current inline viewport origin BEFORE clearing. `Terminal::clear` saves
        // and restores the previous cursor position (typically the bottom row after `draw`),
        // so we must explicitly reset the cursor back to `viewport_top` to prevent downward
        // inline drift and blank-row scrollback pollution across height transitions.
        let viewport_top = self.terminal.get_frame().area().as_position();
        self.terminal.clear()?;
        self.backend.set_cursor_position(viewport_top)?;
        let new_terminal = Terminal::with_options(
            self.backend.clone(),
            TerminalOptions {
                viewport: Viewport::Inline(target_height),
            },
        )?;
        self.terminal = new_terminal;
        self.viewport_height = self.terminal.get_frame().area().height;
        Ok(())
    }
}

fn clamp_viewport_height(desired: u16, term_height: u16) -> u16 {
    if term_height == 0 {
        0
    } else {
        desired.clamp(1, term_height)
    }
}

/// Active fenced code-block context carried across hard-limit stream chunk splits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FenceContext {
    pub marker: char,
    pub length: usize,
    pub info: String,
}

impl FenceContext {
    pub fn opening_line(&self) -> String {
        let fence: String = std::iter::repeat_n(self.marker, self.length).collect();
        if self.info.is_empty() {
            fence
        } else {
            format!("{fence}{}", self.info)
        }
    }

    pub fn closing_line(&self) -> String {
        std::iter::repeat_n(self.marker, self.length).collect()
    }
}

/// Detect whether `input` currently ends inside an unclosed fenced code block and,
/// if so, return its opening [`FenceContext`].
///
/// Follows CommonMark fenced code block rules (up to 3 leading spaces, backtick or tilde
/// runs of length >= 3; closing fence must use the same character with length >= opening
/// length and only trailing whitespace).
pub fn active_open_fence(input: &str) -> Option<FenceContext> {
    let mut open: Option<FenceContext> = None;
    for raw_line in input.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
        if leading_spaces > 3 {
            continue;
        }
        let rest = &line[leading_spaces..];
        let mut chars = rest.chars();
        let Some(first) = chars.next() else {
            continue;
        };
        if first != '`' && first != '~' {
            continue;
        }
        let run_len = 1 + chars.take_while(|&c| c == first).count();
        if run_len < 3 {
            continue;
        }
        let after = &rest[run_len..];
        match &open {
            None => {
                // CommonMark: backtick info strings cannot contain backticks.
                if first == '`' && after.contains('`') {
                    continue;
                }
                open = Some(FenceContext {
                    marker: first,
                    length: run_len,
                    info: after.trim().to_owned(),
                });
            }
            Some(ctx) => {
                if ctx.marker == first && run_len >= ctx.length && after.trim().is_empty() {
                    open = None;
                }
            }
        }
    }
    open
}

/// Manages incremental streaming text, enforcing rendered-line thresholds,
/// fence-aware deferral, hard-limit forced splits with fence continuation,
/// and deduplicated final commits while retaining the full raw message.
#[derive(Debug, Default)]
pub struct LiveStreamChunker {
    full_text: String,
    live_text: String,
    continuation_fence: Option<FenceContext>,
    chunked: bool,
}

impl LiveStreamChunker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn full_text(&self) -> &str {
        &self.full_text
    }

    pub fn live_text(&self) -> &str {
        &self.live_text
    }

    pub fn is_chunked(&self) -> bool {
        self.chunked
    }

    pub fn has_continuation_fence(&self) -> bool {
        self.continuation_fence.is_some()
    }

    /// Build the effective Markdown source for the uncommitted live segment,
    /// prepending the carried fence header when continuing after a hard-limit split.
    pub fn effective_live_source(&self) -> String {
        match &self.continuation_fence {
            Some(ctx) if !self.live_text.is_empty() => {
                format!("{}\n{}", ctx.opening_line(), self.live_text)
            }
            _ => self.live_text.clone(),
        }
    }

    /// Render the currently visible live tail clamped to `max_rows` (never exceeding terminal height).
    pub fn render_live_tail<R>(&self, max_rows: usize, render_fn: R) -> Vec<Line<'static>>
    where
        R: Fn(&str) -> Vec<Line<'static>>,
    {
        if max_rows == 0 || self.live_text.is_empty() {
            return Vec::new();
        }
        let source = self.effective_live_source();
        let lines = render_fn(&source);
        if lines.len() <= max_rows {
            lines
        } else {
            lines[lines.len() - max_rows..].to_vec()
        }
    }

    /// Push a streaming delta and return any rendered lines ready to commit via `insert_before`.
    ///
    /// - `threshold`: rendered-line soft threshold.
    /// - `is_fence_open`: returns `true` when the segment ends inside an unclosed fence.
    /// - `render_fn`: renders a Markdown/text segment into wrapped display lines.
    pub fn push_delta<R, F>(
        &mut self,
        delta: &str,
        threshold: usize,
        render_fn: R,
        is_fence_open: F,
    ) -> Option<Vec<Line<'static>>>
    where
        R: Fn(&str) -> Vec<Line<'static>>,
        F: Fn(&str) -> bool,
    {
        self.push_measured(
            delta,
            threshold,
            |source| render_fn(source).len(),
            &render_fn,
            is_fence_open,
        )
    }

    /// Commit using a display-row estimate independent of the output representation.
    pub fn push_measured<T, M, R, F>(
        &mut self,
        delta: &str,
        threshold: usize,
        measure: M,
        render_fn: R,
        is_fence_open: F,
    ) -> Option<Vec<T>>
    where
        M: FnOnce(&str) -> usize,
        R: Fn(&str) -> Vec<T>,
        F: Fn(&str) -> bool,
    {
        self.full_text.push_str(delta);
        self.live_text.push_str(delta);

        let threshold = threshold.max(1);
        let hard_limit = threshold.saturating_mul(2);
        let effective = self.effective_live_source();
        let rows = measure(&effective);
        if rows < threshold {
            return None;
        }

        let fence_open = is_fence_open(&effective);
        if !fence_open {
            // Avoid splitting mid-line (or mid-fence-opener like "``" before "`rust\n")
            // unless we have reached the hard limit with no newline boundary at all.
            if !self.live_text.ends_with('\n') {
                let (commit_raw, keep_raw) = split_at_last_newline(&self.live_text);
                if !commit_raw.is_empty() {
                    let commit_source = match &self.continuation_fence {
                        Some(ctx) => format!("{}\n{}", ctx.opening_line(), commit_raw),
                        None => commit_raw.to_owned(),
                    };
                    if !is_fence_open(&commit_source) {
                        let committed = render_fn(&commit_source);
                        if !committed.is_empty() {
                            self.live_text = keep_raw.to_owned();
                            self.continuation_fence = None;
                            self.chunked = true;
                            return Some(committed);
                        }
                    }
                }
                if rows < hard_limit {
                    return None;
                }
            }
            let rendered = render_fn(&effective);
            if rendered.is_empty() {
                return None;
            }
            self.live_text.clear();
            self.continuation_fence = None;
            self.chunked = true;
            return Some(rendered);
        }

        if rows < hard_limit {
            // Unclosed fence below 2x threshold: defer commit; caller renders tail within height cap.
            return None;
        }

        // Hard limit reached inside an unclosed fence: prefer splitting at a complete source line
        // boundary; if that prefix contains only the fence header (rendering zero lines), commit
        // the entire current live buffer so the live region actually shrinks.
        let (commit_raw, keep_raw) = split_at_last_newline(&self.live_text);
        let try_split = |part: &str| -> (Vec<T>, Option<FenceContext>) {
            let commit_source = match &self.continuation_fence {
                Some(ctx) => format!("{}\n{}", ctx.opening_line(), part),
                None => part.to_owned(),
            };
            let next_fence = active_open_fence(&commit_source);
            let closed_source = match &next_fence {
                Some(ctx) => {
                    if commit_source.ends_with('\n') {
                        format!("{commit_source}{}", ctx.closing_line())
                    } else {
                        format!("{commit_source}\n{}", ctx.closing_line())
                    }
                }
                None => commit_source,
            };
            (render_fn(&closed_source), next_fence)
        };

        let (committed_lines, next_fence, remainder) = if !commit_raw.is_empty() {
            let (lines, fence) = try_split(commit_raw);
            if !lines.is_empty() {
                (lines, fence, keep_raw.to_owned())
            } else {
                let (full_lines, full_fence) = try_split(&self.live_text);
                (full_lines, full_fence, String::new())
            }
        } else {
            let (full_lines, full_fence) = try_split(&self.live_text);
            (full_lines, full_fence, String::new())
        };
        if committed_lines.is_empty() {
            return None;
        }
        self.live_text = remainder;
        self.continuation_fence = next_fence;
        self.chunked = true;
        Some(committed_lines)
    }

    /// Flush any uncommitted tail when the message finishes, returning `None` if nothing remains.
    pub fn finish<T, R>(&mut self, render_fn: R) -> Option<Vec<T>>
    where
        R: Fn(&str) -> Vec<T>,
    {
        if self.live_text.is_empty() {
            self.continuation_fence = None;
            return None;
        }
        let source = self.effective_live_source();
        let lines = render_fn(&source);
        self.live_text.clear();
        self.continuation_fence = None;
        if lines.is_empty() { None } else { Some(lines) }
    }
}

fn split_at_last_newline(s: &str) -> (&str, &str) {
    match s.rfind('\n') {
        Some(idx) => (&s[..=idx], &s[idx + 1..]),
        None => ("", s),
    }
}
