//! Inline approval and question state, with replies applied by the runtime.

use std::{collections::BTreeSet, fmt};

use arbitrate_core::i18n;
use arbitrate_tools::callbacks::{ApprovalDecision, ApprovalRequest, AskAnswer, AskQuestion};
use crossterm::event::{KeyCode as Code, KeyEvent, KeyEventKind, KeyModifiers as Mods};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use tokio::sync::oneshot;
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    elm::{CoreMsg, PendingApproval, PendingBatchAsk, PendingSingleAsk},
    input::Editor,
    keynorm::canonical,
    markdown::ThemeKind,
    msg::Target,
    render::{plain_lines, sanitize, truncate_line},
    styles::Palette,
};

const DIFF_ROWS: usize = 24;
const DEFAULT_HEIGHT: u16 = 27;
const DEFAULT_WIDTH: u16 = 80;

#[derive(Default)]
pub struct Modals {
    pending: Vec<Modal>,
    replies: Vec<ModalReply>,
}

enum Modal {
    Approval(Approval),
    Batch(PendingBatchAsk, BatchPicker),
    Single(PendingSingleAsk, Picker),
}

impl Modal {
    fn target(&self) -> Target {
        match self {
            Self::Approval(_) => Target::Approval,
            Self::Batch(..) => Target::Batch,
            Self::Single(..) => Target::Single,
        }
    }

    fn is_closed(&self) -> bool {
        match self {
            Self::Approval(approval) => approval.pending.reply.is_closed(),
            Self::Batch(pending, _) => pending.reply.is_closed(),
            Self::Single(pending, _) => pending.reply.is_closed(),
        }
    }
}

enum Response {
    Approval(oneshot::Sender<ApprovalDecision>, ApprovalDecision),
    Batch(oneshot::Sender<Vec<AskAnswer>>, Vec<AskAnswer>),
    Single(oneshot::Sender<AskAnswer>, AskAnswer),
}

/// A completed selection delivered by the effect driver.
pub struct ModalReply {
    response: Response,
    plan_approval: Option<bool>,
}

impl fmt::Debug for ModalReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModalReply").finish_non_exhaustive()
    }
}

impl ModalReply {
    fn new(response: Response, plan_approval: Option<bool>) -> Self {
        Self {
            response,
            plan_approval,
        }
    }

    /// Per-step or per-call approval for the proposal picker, for display purposes.
    pub fn plan_approval(&self) -> Option<bool> {
        let is_closed = match &self.response {
            Response::Approval(reply, _) => reply.is_closed(),
            Response::Batch(reply, _) => reply.is_closed(),
            Response::Single(reply, _) => reply.is_closed(),
        };
        self.plan_approval.filter(|_| !is_closed)
    }

    /// Deliver the selection. The tool may already have stopped waiting.
    pub fn send(self) {
        match self.response {
            Response::Approval(reply, decision) => {
                let _ = reply.send(decision);
            }
            Response::Batch(reply, answers) => {
                let _ = reply.send(answers);
            }
            Response::Single(reply, answer) => {
                let _ = reply.send(answer);
            }
        }
    }
}

impl Modals {
    pub fn push(&mut self, msg: CoreMsg) {
        self.prune();
        let modal = match msg {
            CoreMsg::ApprovalRequested(pending) => Modal::Approval(Approval::new(pending)),
            CoreMsg::BatchAskRequested(pending) if pending.questions.is_empty() => {
                self.replies.push(ModalReply::new(
                    Response::Batch(pending.reply, vec![]),
                    None,
                ));
                return;
            }
            CoreMsg::BatchAskRequested(pending) => Modal::Batch(pending, BatchPicker::default()),
            CoreMsg::SingleAskRequested(pending) => Modal::Single(pending, Picker::default()),
            _ => return,
        };
        if !modal.is_closed() {
            self.pending.push(modal);
        }
    }

    fn active(&self) -> Option<usize> {
        self.pending
            .iter()
            .enumerate()
            .min_by_key(|(_, modal)| modal.target())
            .map(|(index, _)| index)
    }

    pub fn target(&self) -> Option<Target> {
        self.active().map(|index| self.pending[index].target())
    }

    pub fn is_editing(&self) -> bool {
        let Some(index) = self.active() else {
            return false;
        };
        match &self.pending[index] {
            Modal::Approval(_) => false,
            Modal::Single(_, picker) => picker.editor.is_some(),
            Modal::Batch(_, batch) => batch.picker.editor.is_some(),
        }
    }

    /// Drop all pending callback channels and unsent replies during shutdown.
    pub fn clear(&mut self) {
        self.pending.clear();
        self.replies.clear();
    }

    /// Keep focus stable between drawing and handling a key. A cancelled
    /// request cannot silently transfer a decision to another of the same kind.
    pub fn prune(&mut self) -> bool {
        let active = self.active();
        let mut dismissed = false;
        let mut index = 0;
        self.pending.retain(|modal| {
            let closed = modal.is_closed();
            dismissed |= closed && active == Some(index);
            index += 1;
            !closed
        });
        dismissed
    }

    pub fn take_replies(&mut self) -> Vec<ModalReply> {
        std::mem::take(&mut self.replies)
    }

    pub fn key(&mut self, key: KeyEvent) -> bool {
        self.key_with_height(key, DEFAULT_HEIGHT)
    }

    pub fn key_with_height(&mut self, key: KeyEvent, height: u16) -> bool {
        self.key_in_viewport(key, DEFAULT_WIDTH, height)
    }

    /// Handle one key for the active callback, returning whether to quit after replying.
    pub fn key_in_viewport(&mut self, key: KeyEvent, width: u16, height: u16) -> bool {
        let canonical_key = canonical(key);
        let interrupt = matches!(canonical_key.code, Code::Char('c' | 'C'))
            && canonical_key.modifiers == Mods::CONTROL;
        self.key_with_interrupt(key, width, height, interrupt)
    }

    /// Handle one key for the active callback with caller-resolved interrupt state
    /// (supporting rebound `Action::Interrupt`). Only Approval quits on interrupt;
    /// Single and Batch questions cancel without exiting the TUI.
    pub fn key_with_interrupt(
        &mut self,
        key: KeyEvent,
        width: u16,
        height: u16,
        interrupt: bool,
    ) -> bool {
        if self.prune() {
            return false;
        }
        let Some(index) = self.active() else {
            return false;
        };
        if key.kind == KeyEventKind::Release {
            return false;
        }
        let key = canonical(key);
        let is_approval = matches!(self.pending[index], Modal::Approval(_));
        let finished = match &mut self.pending[index] {
            Modal::Approval(approval) => approval
                .key(key, height, interrupt)
                .map(Completed::Approval),
            Modal::Single(pending, picker) => picker
                .key(&pending.question, key, width, height.into(), interrupt)
                .map(Completed::Single),
            Modal::Batch(pending, batch) => batch
                .key(pending, key, width, height.into(), interrupt)
                .map(Completed::Batch),
        };
        if let Some(finished) = finished {
            let modal = self.pending.remove(index);
            self.replies.push(finished.into_reply(modal));
        }
        interrupt && is_approval
    }

    pub fn paste(&mut self, text: &str) {
        let Some(index) = self.active() else { return };
        let editor = match &mut self.pending[index] {
            Modal::Approval(_) => return,
            Modal::Batch(_, batch) => &mut batch.picker.editor,
            Modal::Single(_, picker) => &mut picker.editor,
        };
        if let Some(editor) = editor {
            let text = sanitize(&text.replace("\r\n", "\n").replace('\r', "\n"));
            let at = editor.cursor();
            editor.replace(at..at, &text);
        }
    }

    pub fn lines(&self, width: u16, height: u16, theme: ThemeKind) -> Vec<Line<'static>> {
        if width == 0 || height == 0 {
            return vec![];
        }
        let Some(index) = self.active() else {
            return vec![];
        };
        let palette = Palette::for_theme(theme);
        match &self.pending[index] {
            Modal::Approval(approval) => approval.lines(width, height, palette),
            Modal::Single(pending, picker) => {
                picker.lines(&pending.question, width, height.into(), palette)
            }
            Modal::Batch(pending, batch) => {
                batch.lines(&pending.questions, width, height.into(), palette)
            }
        }
    }
}

enum Completed {
    Approval(ApprovalDecision),
    Single(AskAnswer),
    Batch(Vec<AskAnswer>),
}

impl Completed {
    fn into_reply(self, modal: Modal) -> ModalReply {
        match (self, modal) {
            (Self::Approval(decision), Modal::Approval(approval)) => {
                ModalReply::new(Response::Approval(approval.pending.reply, decision), None)
            }
            (Self::Single(answer), Modal::Single(pending, _)) => {
                let selection = proposal_approval(&pending.question, &answer);
                ModalReply::new(Response::Single(pending.reply, answer), selection)
            }
            (Self::Batch(answers), Modal::Batch(pending, _)) => {
                let selection = match (&pending.questions[..], &answers[..]) {
                    ([question], [answer]) => proposal_approval(question, answer),
                    _ => None,
                };
                ModalReply::new(Response::Batch(pending.reply, answers), selection)
            }
            _ => unreachable!("a modal only completes its own callback type"),
        }
    }
}

fn proposal_approval(question: &AskQuestion, answer: &AskAnswer) -> Option<bool> {
    let proposal_options = [
        ("approve", "Go ahead — ask per call"),
        ("approve_batch", "Go ahead — auto-approve per step"),
        ("adjust", "Adjust"),
        ("cancel", "Cancel /plan"),
    ];
    if question.multi_select
        || question.header.is_some()
        || !question.id.is_empty()
        || !question.prompt.contains("\n\nPlan:\n  1. ")
        || !question
            .options
            .iter()
            .map(|option| (option.id.as_str(), option.label.as_str()))
            .eq(proposal_options)
        || answer.cancelled
    {
        return None;
    }
    match answer.chosen_ids.first().map(String::as_str) {
        Some("approve") => Some(false),
        Some("approve_batch") => Some(true),
        _ => None,
    }
}

struct Approval {
    pending: PendingApproval,
    diff: String,
    count: usize,
    stats: (usize, usize, usize),
    offset: usize,
}

impl Approval {
    fn new(mut pending: PendingApproval) -> Self {
        let diff = sanitize(&pending.request.diff.take().unwrap_or_default());
        let mut stats = (0, 0, 0);
        let mut count = 0;
        for line in diff.trim_end_matches('\n').lines() {
            count += 1;
            match diff_kind(line) {
                DiffKind::Hunk => stats.0 += 1,
                DiffKind::Added => stats.1 += 1,
                DiffKind::Removed => stats.2 += 1,
                DiffKind::Context => {}
            }
        }
        Self {
            pending,
            diff,
            count,
            stats,
            offset: 0,
        }
    }

    fn body_rows(&self, height: u16) -> usize {
        let room = usize::from(height).saturating_sub(3).min(DIFF_ROWS);
        if self.count > room && room >= 3 {
            room - 2
        } else {
            room
        }
    }

    fn key(&mut self, key: KeyEvent, height: u16, interrupt: bool) -> Option<ApprovalDecision> {
        if interrupt {
            return Some(ApprovalDecision::Deny { reason: None });
        }
        if !(key.modifiers - Mods::SHIFT).is_empty() {
            return None;
        }
        let body = self.body_rows(height);
        let limit = self.count.saturating_sub(body.max(1));
        let offset = self.offset.min(limit);
        match key.code {
            Code::Char('j' | 'J') => self.offset = offset.saturating_add(1).min(limit),
            Code::Char('k' | 'K') => self.offset = offset.saturating_sub(1),
            _ if key.kind != KeyEventKind::Press => {}
            Code::Enter | Code::Char('y' | 'Y') => return Some(ApprovalDecision::AllowOnce),
            Code::Char('a' | 'A') => return Some(ApprovalDecision::AllowKindForSession),
            Code::Esc | Code::Char('n' | 'N') => {
                return Some(ApprovalDecision::Deny { reason: None });
            }
            _ => {}
        }
        None
    }

    fn lines(&self, width: u16, height: u16, palette: Palette) -> Vec<Line<'static>> {
        let ApprovalRequest {
            kind,
            path,
            command,
            summary,
            ..
        } = &self.pending.request;
        let mut subject = kind.clone();
        let mut summarized = summary.is_empty() || summary == kind;
        if let Some(path) = path {
            let path = path.display();
            subject.push_str(&format!(" {path}"));
            if summary == &format!("{kind}: {path}") {
                subject.push_str(" (outside CWD)");
                summarized = true;
            }
        }
        if let Some(command) = command {
            subject.push_str(&format!(" {command}"));
            summarized |= kind == "bash" && summary.starts_with("bash: ");
        }
        if !summarized {
            subject.push_str(&format!(" · {summary}"));
        }
        let mut lines = vec![truncate_line(
            &format!("⚠ approve {subject}?"),
            width,
            palette.accent,
        )];
        if self.count > 0 && height >= 3 {
            let (hunks, added, removed) = self.stats;
            let mut stats = format!("{hunks} hunks · +{added} -{removed}");
            let body = self.body_rows(height);
            let overflow = self.count > body;
            if overflow {
                stats.push_str(&format!(" · {} lines", self.count));
            }
            lines.push(truncate_line(&stats, width, palette.muted));
            let markers = overflow && height >= 6;
            let offset = self.offset.min(self.count.saturating_sub(body));
            if markers {
                let text = if offset == 0 {
                    "  (top of diff)".into()
                } else {
                    format!("  … {offset} lines above")
                };
                lines.push(truncate_line(&text, width, palette.muted));
            }
            lines.extend(self.diff.lines().skip(offset).take(body).map(|line| {
                let style = match diff_kind(line) {
                    DiffKind::Hunk => palette.user,
                    DiffKind::Added => palette.success,
                    DiffKind::Removed => palette.error,
                    DiffKind::Context => palette.muted,
                };
                truncate_line(line, width, style)
            }));
            if markers {
                let below = self.count - offset - body;
                let text = if below == 0 {
                    "  (end of diff)".into()
                } else {
                    format!("  … {below} lines below · [j/k] scroll")
                };
                lines.push(truncate_line(&text, width, palette.muted));
            }
        }
        if height > 1 {
            lines.push(truncate_line(
                &format!("[y/Enter] allow once · [a] allow {kind} for this session · [n/Esc] deny"),
                width,
                palette.muted,
            ));
        }
        lines
    }
}

enum DiffKind {
    Hunk,
    Added,
    Removed,
    Context,
}

fn diff_kind(line: &str) -> DiffKind {
    if line.starts_with("@@") {
        DiffKind::Hunk
    } else if line.starts_with("+++") || line.starts_with("---") {
        DiffKind::Context
    } else if line.starts_with('+') {
        DiffKind::Added
    } else if line.starts_with('-') {
        DiffKind::Removed
    } else {
        DiffKind::Context
    }
}

#[derive(Default)]
struct Picker {
    cursor: usize,
    selected: BTreeSet<usize>,
    editor: Option<Editor>,
    prompt_offset: usize,
}

impl Picker {
    fn preview<'a>(&self, question: &'a AskQuestion) -> Option<&'a str> {
        question
            .options
            .get(self.cursor)
            .and_then(|o| o.preview.as_deref())
            .filter(|s| !s.is_empty())
    }
    fn choices_area(&self, question: &AskQuestion, width: u16, height: usize) -> (u16, usize) {
        match (self.preview(question), width, height) {
            (Some(_), 100.., _) => (width / 2 - 1, height),
            (Some(_), _, 5..) => (width, height - 2),
            _ => (width, height),
        }
    }
    fn key(
        &mut self,
        question: &AskQuestion,
        key: KeyEvent,
        width: u16,
        height: usize,
        interrupt: bool,
    ) -> Option<AskAnswer> {
        if interrupt {
            return Some(answer(vec![], String::new(), true));
        }
        if let Some(editor) = &mut self.editor {
            if key.modifiers.is_empty() && key.kind == KeyEventKind::Press {
                match key.code {
                    Code::Esc => {
                        self.editor = None;
                        return None;
                    }
                    Code::Enter => {
                        let text = editor.text().trim();
                        return (!text.is_empty()).then(|| answer(vec![], text.to_owned(), false));
                    }
                    _ => {}
                }
            }
            editor.key(key, width);
            return None;
        }
        if !key.modifiers.is_empty() {
            return None;
        }
        let other = question.options.len();
        let (width, height) = self.choices_area(question, width, height);
        match key.code {
            Code::Up => self.cursor = self.cursor.saturating_sub(1),
            Code::Down => self.cursor = (self.cursor + 1).min(other),
            Code::PageUp => {
                self.prompt_offset = self
                    .prompt_offset
                    .saturating_sub(prompt_rows(height, other + 1));
            }
            Code::PageDown => {
                let rows =
                    plain_lines(&format!("? {}", question.prompt), width, Style::default()).len();
                let visible = prompt_rows(height, other + 1);
                self.prompt_offset =
                    (self.prompt_offset + visible).min(rows.saturating_sub(visible));
            }
            _ if key.kind != KeyEventKind::Press => {}
            Code::Esc => return Some(answer(vec![], String::new(), true)),
            Code::Char(' ') if question.multi_select => {
                if !self.selected.remove(&self.cursor) {
                    if self.cursor == other {
                        self.selected.clear();
                    }
                    self.selected.remove(&other);
                    self.selected.insert(self.cursor);
                }
            }
            Code::Enter => {
                let chosen = if self.selected.is_empty() {
                    vec![self.cursor]
                } else {
                    self.selected.iter().copied().collect()
                };
                if chosen == [other] {
                    self.editor = Some(Editor::default());
                } else {
                    let ids = chosen
                        .into_iter()
                        .map(|i| question.options[i].id.clone())
                        .collect();
                    return Some(answer(ids, String::new(), false));
                }
            }
            _ => {}
        }
        None
    }

    fn lines(
        &self,
        question: &AskQuestion,
        width: u16,
        height: usize,
        palette: Palette,
    ) -> Vec<Line<'static>> {
        if height == 0 {
            return vec![];
        }
        if let Some(editor) = &self.editor {
            let (input, x, y) = editor.layout(width);
            let budget = if height >= 3 { height - 2 } else { height };
            let skip = (usize::from(y) + 1).saturating_sub(budget);
            let mut lines = Vec::new();
            if height >= 3 {
                lines.push(truncate_line(
                    &format!("? {}", question.prompt),
                    width,
                    palette.accent,
                ));
            }
            lines.extend(input.into_iter().enumerate().skip(skip).take(budget).map(
                |(index, mut line)| {
                    if index == usize::from(y) {
                        highlight_cursor(&mut line, usize::from(x));
                    }
                    line
                },
            ));
            if height >= 3 {
                lines.push(truncate_line(
                    "Enter submit · Esc return to choices",
                    width,
                    palette.muted,
                ));
            }
            return lines;
        }

        let preview = self.preview(question);
        let full_height = height;
        let (left, height) = self.choices_area(question, width, height);
        let side = left != width;
        let count = question.options.len() + 1;
        let prompt_visible = prompt_rows(height, count);
        let mut lines = plain_lines(&format!("? {}", question.prompt), left, palette.accent);
        let has_more = lines.len() > prompt_visible;
        let offset = self
            .prompt_offset
            .min(lines.len().saturating_sub(prompt_visible));
        lines = lines
            .into_iter()
            .skip(offset)
            .take(prompt_visible)
            .collect();
        let hint_visible = height >= 3;
        let choices_visible = count.min(height - lines.len() - usize::from(hint_visible));
        let first = (self.cursor + 1).saturating_sub(choices_visible);
        for i in first..first + choices_visible {
            let selected = self.selected.contains(&i);
            let style = if self.cursor == i {
                palette.accent
            } else if selected {
                palette.user
            } else {
                palette.text
            };
            let marker = if self.cursor == i { "▸ " } else { "  " };
            let check = match (question.multi_select, selected) {
                (true, true) => "[x] ",
                (true, false) => "[ ] ",
                (false, _) => "",
            };
            let description = question.options.get(i).map_or_else(
                || "Other — type your own answer".to_owned(),
                |option| {
                    option.description.as_ref().map_or_else(
                        || option.label.clone(),
                        |description| format!("{}  {description}", option.label),
                    )
                },
            );
            lines.push(truncate_line(
                &format!("{marker}{check}{description}"),
                left,
                style,
            ));
        }
        if hint_visible {
            let key = if question.multi_select {
                "menu.hint.toggle"
            } else {
                "menu.hint.simple"
            };
            let mut hint = i18n::t(key, &[]);
            if has_more {
                hint.insert_str(0, "PgUp/PgDn read question · ");
            }
            lines.push(truncate_line(&hint, left, palette.muted));
        }
        if let Some(preview) = preview {
            if side {
                let preview = preview_panel(preview, width - left - 2, palette);
                lines.resize_with(lines.len().max(preview.len().min(height)), Line::default);
                for (line, panel) in lines.iter_mut().zip(preview) {
                    line.spans.push(Span::raw(
                        " ".repeat(usize::from(left).saturating_sub(line.width()) + 2),
                    ));
                    line.spans.extend(panel.spans);
                }
            } else {
                lines.extend(
                    preview_panel(preview, width, palette)
                        .into_iter()
                        .take(full_height - lines.len()),
                );
            }
        }
        lines
    }
}

fn prompt_rows(height: usize, choices: usize) -> usize {
    if height <= 1 {
        0
    } else {
        height.saturating_sub(choices + 1).max(1)
    }
}

fn highlight_cursor(line: &mut Line<'static>, column: usize) {
    let text = line.to_string();
    let mut cells = 0;
    let cursor = text.grapheme_indices(true).find(|(_, grapheme)| {
        cells += unicode_width::UnicodeWidthStr::width(*grapheme);
        cells > column
    });
    let (at, grapheme) = cursor.unwrap_or((text.len(), " "));
    let after = (at + grapheme.len()).min(text.len());
    line.spans = vec![
        Span::raw(text[..at].to_owned()),
        Span::styled(
            grapheme.to_owned(),
            Style::new().add_modifier(Modifier::REVERSED),
        ),
        Span::raw(text[after..].to_owned()),
    ];
}

fn answer(chosen_ids: Vec<String>, free_text: String, cancelled: bool) -> AskAnswer {
    AskAnswer {
        chosen_ids,
        free_text,
        cancelled,
    }
}

fn preview_panel(preview: &str, width: u16, palette: Palette) -> Vec<Line<'static>> {
    let preview = sanitize(preview);
    let mut source = preview.split('\n');
    let mut truncated = false;
    let mut lines = Vec::new();
    let interior = width.saturating_sub(4);
    let boxed = interior > 0;
    if boxed {
        lines.push(Line::styled(
            format!("┌{}┐", "─".repeat(usize::from(width - 2))),
            palette.muted,
        ));
    }
    for row in source.by_ref().take(12) {
        let mut scalars = 0;
        let end = row
            .grapheme_indices(true)
            .find_map(|(offset, grapheme)| {
                scalars += grapheme.chars().count();
                (scalars > 80).then_some(offset)
            })
            .unwrap_or(row.len());
        truncated |= end < row.len();
        lines.push(panel_row(&row[..end], width, boxed, palette.muted));
    }
    if truncated || source.next().is_some() {
        lines.push(panel_row("[truncated]", width, boxed, palette.muted));
    }
    if boxed {
        lines.push(Line::styled(
            format!("└{}┘", "─".repeat(usize::from(width - 2))),
            palette.muted,
        ));
    }
    lines
}

fn panel_row(text: &str, width: u16, boxed: bool, style: Style) -> Line<'static> {
    if !boxed {
        return truncate_line(text, width, style);
    }
    let interior = usize::from(width - 4);
    let mut row = truncate_line(text, width - 4, style);
    let padding = interior.saturating_sub(row.width());
    row.spans.insert(0, Span::styled("│ ", style));
    row.spans
        .push(Span::styled(format!("{} │", " ".repeat(padding)), style));
    row
}

#[derive(Default)]
struct BatchPicker {
    answers: Vec<AskAnswer>,
    picker: Picker,
}

impl BatchPicker {
    fn stack_space(&self, total: usize, height: usize) -> usize {
        if total > 1 {
            height.saturating_sub(4).min(self.answers.len() + 2)
        } else {
            0
        }
    }

    fn key(
        &mut self,
        pending: &PendingBatchAsk,
        key: KeyEvent,
        width: u16,
        height: usize,
        interrupt: bool,
    ) -> Option<Vec<AskAnswer>> {
        let index = self.answers.len();
        let total = pending.questions.len();
        let height = height - self.stack_space(total, height);
        let answer = self
            .picker
            .key(&pending.questions[index], key, width, height, interrupt)?;
        let cancelled = answer.cancelled;
        pending.progress.push_answer(answer.clone());
        self.answers.push(answer);
        self.picker = Picker::default();
        (cancelled || self.answers.len() == total).then(|| pending.progress.finish_cancelled(total))
    }

    fn lines(
        &self,
        questions: &[AskQuestion],
        width: u16,
        height: usize,
        palette: Palette,
    ) -> Vec<Line<'static>> {
        let index = self.answers.len();
        let total = questions.len();
        let stack = self.stack_space(total, height);
        let mut lines = Vec::new();
        if stack > 0 {
            lines.push(truncate_line(
                &format!("? {total} questions · {} of {total}", index + 1),
                width,
                palette.accent,
            ));
        }
        let summaries = questions.iter().zip(&self.answers).enumerate();
        for (i, (question, answer)) in summaries.skip(index.saturating_sub(stack.saturating_sub(2)))
        {
            lines.push(truncate_line(
                &format!("  ✓ {}: {}", topic(question, i), summary(question, answer)),
                width,
                palette.muted,
            ));
        }
        if stack >= 2 {
            lines.push(truncate_line(
                &format!("▸ {}", topic(&questions[index], index)),
                width,
                palette.user,
            ));
        }
        lines.extend(
            self.picker
                .lines(&questions[index], width, height - lines.len(), palette),
        );
        for (i, question) in questions
            .iter()
            .enumerate()
            .skip(index + 1)
            .take(height - lines.len())
        {
            lines.push(truncate_line(
                &format!("  · {}", topic(question, i)),
                width,
                palette.muted,
            ));
        }
        lines
    }
}

fn topic(question: &AskQuestion, index: usize) -> String {
    question
        .header
        .as_ref()
        .filter(|header| !header.is_empty())
        .cloned()
        .unwrap_or_else(|| format!("Question {}", index + 1))
}

fn summary(question: &AskQuestion, answer: &AskAnswer) -> String {
    if !answer.free_text.is_empty() {
        return format!(
            "\"{}\"",
            truncate_line(&answer.free_text, 40, Style::default())
        );
    }
    answer
        .chosen_ids
        .iter()
        .map(|id| {
            question
                .options
                .iter()
                .find(|option| option.id == *id)
                .map_or(id.as_str(), |option| option.label.as_str())
        })
        .collect::<Vec<_>>()
        .join(", ")
}
