//! Pure-Rust Markdown renderer and lightweight lexical syntax highlighter (Scheme A).
//!
//! Built strictly on `pulldown-cmark`, `unicode-segmentation`, `unicode-width`, and
//! `ratatui` with zero C dependencies (`onig_sys`-free). Enforces strict display-width
//! bounds (`line.width() <= width` for every `width >= 1`) without magnifying narrow widths.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::terminal::active_open_fence;

/// Supported color themes for Markdown and syntax highlighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeKind {
    Dark,
    Light,
}

/// Palette styles exposed for deterministic theme & syntax assertions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkdownPalette {
    pub text: Style,
    pub h1: Style,
    pub h2: Style,
    pub h3: Style,
    pub quote_bar: Style,
    pub quote_text: Style,
    pub list_marker: Style,
    pub inline_code: Style,
    pub code_plain: Style,
    pub code_keyword: Style,
    pub code_string: Style,
    pub code_comment: Style,
    pub code_number: Style,
    pub code_header: Style,
    pub diff_add: Style,
    pub diff_remove: Style,
    pub diff_hunk: Style,
    pub table_header: Style,
    pub table_border: Style,
    pub link: Style,
}

impl MarkdownPalette {
    pub fn for_theme(theme: ThemeKind) -> Self {
        match theme {
            ThemeKind::Dark => Self {
                text: Style::default().fg(Color::Reset),
                h1: Style::default()
                    .fg(Color::Rgb(125, 211, 252))
                    .add_modifier(Modifier::BOLD),
                h2: Style::default()
                    .fg(Color::Rgb(165, 180, 252))
                    .add_modifier(Modifier::BOLD),
                h3: Style::default()
                    .fg(Color::Rgb(148, 163, 184))
                    .add_modifier(Modifier::BOLD),
                quote_bar: Style::default().fg(Color::Rgb(100, 116, 139)),
                quote_text: Style::default()
                    .fg(Color::Rgb(148, 163, 184))
                    .add_modifier(Modifier::ITALIC),
                list_marker: Style::default().fg(Color::Rgb(125, 211, 252)),
                inline_code: Style::default().fg(Color::Rgb(253, 224, 71)),
                code_plain: Style::default().fg(Color::Rgb(226, 232, 240)),
                code_keyword: Style::default()
                    .fg(Color::Rgb(192, 132, 252))
                    .add_modifier(Modifier::BOLD),
                code_string: Style::default().fg(Color::Rgb(134, 239, 172)),
                code_comment: Style::default()
                    .fg(Color::Rgb(100, 116, 139))
                    .add_modifier(Modifier::ITALIC),
                code_number: Style::default().fg(Color::Rgb(251, 191, 36)),
                code_header: Style::default().fg(Color::Rgb(148, 163, 184)),
                diff_add: Style::default().fg(Color::Rgb(74, 222, 128)),
                diff_remove: Style::default().fg(Color::Rgb(248, 113, 113)),
                diff_hunk: Style::default().fg(Color::Rgb(148, 163, 184)),
                table_header: Style::default()
                    .fg(Color::Rgb(125, 211, 252))
                    .add_modifier(Modifier::BOLD),
                table_border: Style::default().fg(Color::Rgb(71, 85, 105)),
                link: Style::default()
                    .fg(Color::Rgb(96, 165, 250))
                    .add_modifier(Modifier::UNDERLINED),
            },
            ThemeKind::Light => Self {
                text: Style::default().fg(Color::Rgb(30, 41, 59)),
                h1: Style::default()
                    .fg(Color::Rgb(3, 105, 161))
                    .add_modifier(Modifier::BOLD),
                h2: Style::default()
                    .fg(Color::Rgb(67, 56, 202))
                    .add_modifier(Modifier::BOLD),
                h3: Style::default()
                    .fg(Color::Rgb(51, 65, 85))
                    .add_modifier(Modifier::BOLD),
                quote_bar: Style::default().fg(Color::Rgb(100, 116, 139)),
                quote_text: Style::default()
                    .fg(Color::Rgb(71, 85, 105))
                    .add_modifier(Modifier::ITALIC),
                list_marker: Style::default().fg(Color::Rgb(3, 105, 161)),
                inline_code: Style::default().fg(Color::Rgb(161, 98, 7)),
                code_plain: Style::default().fg(Color::Rgb(30, 41, 59)),
                code_keyword: Style::default()
                    .fg(Color::Rgb(126, 34, 206))
                    .add_modifier(Modifier::BOLD),
                code_string: Style::default().fg(Color::Rgb(21, 128, 61)),
                code_comment: Style::default()
                    .fg(Color::Rgb(100, 116, 139))
                    .add_modifier(Modifier::ITALIC),
                code_number: Style::default().fg(Color::Rgb(180, 83, 9)),
                code_header: Style::default().fg(Color::Rgb(71, 85, 105)),
                diff_add: Style::default().fg(Color::Rgb(21, 128, 61)),
                diff_remove: Style::default().fg(Color::Rgb(185, 28, 28)),
                diff_hunk: Style::default().fg(Color::Rgb(100, 116, 139)),
                table_header: Style::default()
                    .fg(Color::Rgb(3, 105, 161))
                    .add_modifier(Modifier::BOLD),
                table_border: Style::default().fg(Color::Rgb(148, 163, 184)),
                link: Style::default()
                    .fg(Color::Rgb(29, 78, 216))
                    .add_modifier(Modifier::UNDERLINED),
            },
        }
    }
}

/// Returns `true` when `input` currently ends inside an unclosed fenced code block
/// (`` ``` `` or `~~~`, up to 3 leading spaces, matching fence character and >= opening length).
pub fn unclosed_fence(input: &str) -> bool {
    active_open_fence(input).is_some()
}

/// Measure display width of a rendered [`Line`] using `unicode-width`.
pub fn line_display_width(line: &Line<'_>) -> usize {
    line.spans
        .iter()
        .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
        .sum()
}

/// Render Markdown into wrapped [`Line<'static>`] strictly constrained to `width` display columns.
///
/// - `width == 0` returns an empty `Vec`.
/// - For every `width >= 1`, every returned line satisfies `line_display_width(&line) <= width`.
/// - Wrapping operates on complete Unicode grapheme clusters; a single cluster wider than the
///   available line width degrades to `"?"` while keeping source text lossless on wider re-renders.
pub fn render_markdown(input: &str, width: u16, theme: ThemeKind) -> Vec<Line<'static>> {
    let max_width = usize::from(width);
    if max_width == 0 || input.is_empty() {
        return Vec::new();
    }

    let palette = MarkdownPalette::for_theme(theme);
    let mut renderer = Renderer::new(max_width, palette);
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);

    for event in Parser::new_ext(input, opts) {
        renderer.handle_event(event);
    }
    renderer.finish()
}

#[derive(Clone)]
struct StyledChunk {
    text: String,
    style: Style,
}

struct ListState {
    ordered: bool,
    next_index: u64,
}

struct TableBuilder {
    in_head: bool,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
    current_row: Vec<String>,
    current_cell: String,
}

impl TableBuilder {
    fn new() -> Self {
        Self {
            in_head: false,
            headers: Vec::new(),
            rows: Vec::new(),
            current_row: Vec::new(),
            current_cell: String::new(),
        }
    }
}

struct Renderer {
    max_width: usize,
    palette: MarkdownPalette,
    lines: Vec<Line<'static>>,
    style_stack: Vec<Style>,
    pending: Vec<StyledChunk>,
    quote_depth: usize,
    list_stack: Vec<ListState>,
    pending_list_marker: Option<String>,
    heading: Option<HeadingLevel>,
    in_code_block: bool,
    code_lang: String,
    code_buf: String,
    table: Option<TableBuilder>,
    need_blank_before_block: bool,
}

impl Renderer {
    fn new(max_width: usize, palette: MarkdownPalette) -> Self {
        Self {
            max_width,
            palette,
            lines: Vec::new(),
            style_stack: vec![palette.text],
            pending: Vec::new(),
            quote_depth: 0,
            list_stack: Vec::new(),
            pending_list_marker: None,
            heading: None,
            in_code_block: false,
            code_lang: String::new(),
            code_buf: String::new(),
            table: None,
            need_blank_before_block: false,
        }
    }

    fn current_style(&self) -> Style {
        let mut style = *self.style_stack.last().unwrap_or(&self.palette.text);
        if self.quote_depth > 0 && self.heading.is_none() {
            style = style.patch(self.palette.quote_text);
        }
        style
    }

    fn push_blank_separator(&mut self) {
        if self.need_blank_before_block && !self.lines.is_empty() {
            let last_empty = self
                .lines
                .last()
                .is_some_and(|l| l.spans.iter().all(|s| s.content.is_empty()));
            if !last_empty {
                self.lines.push(Line::default());
            }
        }
        self.need_blank_before_block = false;
    }

    fn handle_event(&mut self, event: Event<'_>) {
        if self.table.is_some() {
            self.handle_table_event(event);
            return;
        }
        match event {
            Event::Start(tag) => self.start_tag(tag),
            Event::End(tag) => self.end_tag(tag),
            Event::Text(text) => {
                if self.in_code_block {
                    self.code_buf.push_str(&text);
                } else {
                    let style = self.current_style();
                    self.push_inline_sanitized(&text, style);
                }
            }
            Event::Code(code) => {
                let style = self.palette.inline_code;
                self.push_inline_sanitized(&code, style);
            }
            Event::SoftBreak => {
                let style = self.current_style();
                self.pending.push(StyledChunk {
                    text: " ".into(),
                    style,
                });
            }
            Event::HardBreak => {
                self.flush_inline(false);
            }
            Event::Rule => {
                self.flush_inline(true);
                self.push_blank_separator();
                let bar = "─".repeat(self.max_width.min(40));
                self.lines
                    .push(Line::from(Span::styled(bar, self.palette.table_border)));
                self.need_blank_before_block = true;
            }
            Event::TaskListMarker(checked) => {
                let marker = if checked { "[x] " } else { "[ ] " };
                self.pending.push(StyledChunk {
                    text: marker.into(),
                    style: self.palette.list_marker,
                });
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                let style = self.current_style();
                self.push_inline_sanitized(&html, style);
            }
            Event::FootnoteReference(label) => {
                let style = self.current_style();
                self.pending.push(StyledChunk {
                    text: format!("[{label}]"),
                    style,
                });
            }
            Event::InlineMath(m) | Event::DisplayMath(m) => {
                self.pending.push(StyledChunk {
                    text: m.into_string(),
                    style: self.palette.inline_code,
                });
            }
        }
    }

    fn start_tag(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                if self.list_stack.is_empty() {
                    self.push_blank_separator();
                }
            }
            Tag::Heading { level, .. } => {
                self.flush_inline(true);
                self.push_blank_separator();
                self.heading = Some(level);
                let style = match level {
                    HeadingLevel::H1 => self.palette.h1,
                    HeadingLevel::H2 => self.palette.h2,
                    _ => self.palette.h3,
                };
                self.style_stack.push(style);
            }
            Tag::BlockQuote(_) => {
                self.flush_inline(true);
                if self.quote_depth == 0 && self.list_stack.is_empty() {
                    self.push_blank_separator();
                }
                self.quote_depth += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush_inline(true);
                self.push_blank_separator();
                self.in_code_block = true;
                self.code_buf.clear();
                self.code_lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase(),
                    CodeBlockKind::Indented => String::new(),
                };
            }
            Tag::List(start) => {
                self.flush_inline(true);
                if self.list_stack.is_empty() {
                    self.push_blank_separator();
                }
                self.list_stack.push(ListState {
                    ordered: start.is_some(),
                    next_index: start.unwrap_or(1),
                });
            }
            Tag::Item => {
                self.flush_inline(true);
                let marker = if let Some(top) = self.list_stack.last_mut() {
                    if top.ordered {
                        let idx = top.next_index;
                        top.next_index = top.next_index.saturating_add(1);
                        format!("{idx}. ")
                    } else {
                        "• ".to_owned()
                    }
                } else {
                    "• ".to_owned()
                };
                self.pending_list_marker = Some(marker);
            }
            Tag::Emphasis => {
                let s = self.current_style().add_modifier(Modifier::ITALIC);
                self.style_stack.push(s);
            }
            Tag::Strong => {
                let s = self.current_style().add_modifier(Modifier::BOLD);
                self.style_stack.push(s);
            }
            Tag::Strikethrough => {
                let s = self.current_style().add_modifier(Modifier::CROSSED_OUT);
                self.style_stack.push(s);
            }
            Tag::Link { .. } => {
                self.style_stack.push(self.palette.link);
            }
            Tag::Table(_) => {
                self.flush_inline(true);
                self.push_blank_separator();
                self.table = Some(TableBuilder::new());
            }
            _ => {}
        }
    }

    fn end_tag(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush_inline(true);
                if self.list_stack.is_empty() {
                    self.need_blank_before_block = true;
                }
            }
            TagEnd::Heading(_) => {
                self.flush_inline(true);
                self.heading = None;
                if self.style_stack.len() > 1 {
                    self.style_stack.pop();
                }
                self.need_blank_before_block = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_inline(true);
                self.quote_depth = self.quote_depth.saturating_sub(1);
                if self.quote_depth == 0 && self.list_stack.is_empty() {
                    self.need_blank_before_block = true;
                }
            }
            TagEnd::CodeBlock => {
                let lang = std::mem::take(&mut self.code_lang);
                let code = std::mem::take(&mut self.code_buf);
                self.in_code_block = false;
                self.render_code_block(&lang, &code);
                self.need_blank_before_block = true;
            }
            TagEnd::List(_) => {
                self.flush_inline(true);
                self.list_stack.pop();
                if self.list_stack.is_empty() {
                    self.need_blank_before_block = true;
                }
            }
            TagEnd::Item => {
                self.flush_inline(true);
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link => {
                if self.style_stack.len() > 1 {
                    self.style_stack.pop();
                }
            }
            _ => {}
        }
    }

    fn handle_table_event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(Tag::TableHead) => {
                if let Some(t) = self.table.as_mut() {
                    t.in_head = true;
                    t.current_row.clear();
                }
            }
            Event::End(TagEnd::TableHead) => {
                if let Some(t) = self.table.as_mut() {
                    t.headers = std::mem::take(&mut t.current_row);
                    t.in_head = false;
                }
            }
            Event::Start(Tag::TableRow) => {
                if let Some(t) = self.table.as_mut() {
                    t.current_row.clear();
                }
            }
            Event::End(TagEnd::TableRow) => {
                if let Some(t) = self.table.as_mut() {
                    let row = std::mem::take(&mut t.current_row);
                    if !row.is_empty() {
                        t.rows.push(row);
                    }
                }
            }
            Event::Start(Tag::TableCell) => {
                if let Some(t) = self.table.as_mut() {
                    t.current_cell.clear();
                }
            }
            Event::End(TagEnd::TableCell) => {
                if let Some(t) = self.table.as_mut() {
                    let cell = std::mem::take(&mut t.current_cell).trim().to_owned();
                    t.current_row.push(cell);
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some(table) = self.table.take() {
                    self.render_table(&table);
                    self.need_blank_before_block = true;
                }
            }
            Event::Text(text) | Event::Code(text) | Event::Html(text) | Event::InlineHtml(text) => {
                if let Some(t) = self.table.as_mut() {
                    for ch in text.chars() {
                        match ch {
                            '\t' | '\n' | '\r' => t.current_cell.push(' '),
                            _ => t.current_cell.push(ch),
                        }
                    }
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(t) = self.table.as_mut() {
                    t.current_cell.push(' ');
                }
            }
            _ => {}
        }
    }

    fn build_prefixes(&mut self) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
        let mut first = Vec::new();
        let mut cont = Vec::new();

        for _ in 0..self.quote_depth {
            first.push(Span::styled("│ ", self.palette.quote_bar));
            cont.push(Span::styled("│ ", self.palette.quote_bar));
        }

        let list_depth = self.list_stack.len();
        if list_depth > 0 {
            let indent_spaces = "  ".repeat(list_depth.saturating_sub(1));
            if !indent_spaces.is_empty() {
                first.push(Span::raw(indent_spaces.clone()));
                cont.push(Span::raw(indent_spaces));
            }
            if let Some(marker) = self.pending_list_marker.take() {
                let marker_w = UnicodeWidthStr::width(marker.as_str());
                first.push(Span::styled(marker, self.palette.list_marker));
                cont.push(Span::raw(" ".repeat(marker_w)));
            } else {
                cont.push(Span::raw("  "));
                first.push(Span::raw("  "));
            }
        }

        // Prefix must always leave at least 1 column for body text when max_width >= 1.
        let max_prefix = self.max_width.saturating_sub(1);
        let first = clamp_prefix_spans(first, max_prefix);
        let cont = clamp_prefix_spans(cont, max_prefix);
        (first, cont)
    }

    fn flush_inline(&mut self, consume_empty_marker: bool) {
        if self.pending.is_empty() {
            if consume_empty_marker {
                self.pending_list_marker = None;
            }
            return;
        }
        let chunks = std::mem::take(&mut self.pending);
        let (first_prefix, cont_prefix) = self.build_prefixes();
        let wrapped = wrap_styled_chunks(&chunks, self.max_width, &first_prefix, &cont_prefix);
        self.lines.extend(wrapped);
    }

    fn push_inline_sanitized(&mut self, text: &str, style: Style) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut parts = normalized.split('\n').peekable();
        while let Some(part) = parts.next() {
            let clean = part.replace('\t', "    ");
            if !clean.is_empty() {
                self.pending.push(StyledChunk { text: clean, style });
            }
            if parts.peek().is_some() {
                self.flush_inline(false);
            }
        }
    }

    fn render_code_block(&mut self, lang: &str, code: &str) {
        let prefix_base: Vec<Span<'static>> = (0..self.quote_depth)
            .map(|_| Span::styled("│ ", self.palette.quote_bar))
            .collect();
        let code_indent = if self.max_width >= 4 {
            let mut p = prefix_base.clone();
            p.push(Span::raw("  "));
            clamp_prefix_spans(p, self.max_width.saturating_sub(1))
        } else {
            clamp_prefix_spans(prefix_base, self.max_width.saturating_sub(1))
        };

        let body = code.strip_suffix('\n').unwrap_or(code);
        let lang_kind = Language::from_tag(lang);

        if body.is_empty() {
            return;
        }
        for raw_line in body.split('\n') {
            let line_text = raw_line.replace('\r', "").replace('\t', "    ");
            let highlighted = highlight_code_line(lang_kind, &line_text, &self.palette);
            if highlighted.is_empty() {
                self.lines.push(Line::from(code_indent.clone()));
            } else {
                let wrapped =
                    wrap_styled_chunks(&highlighted, self.max_width, &code_indent, &code_indent);
                self.lines.extend(wrapped);
            }
        }
    }

    fn render_table(&mut self, table: &TableBuilder) {
        let col_count = table
            .headers
            .len()
            .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));
        if col_count == 0 {
            return;
        }

        let mut col_widths = vec![0usize; col_count];
        for (i, h) in table.headers.iter().enumerate() {
            col_widths[i] = col_widths[i].max(UnicodeWidthStr::width(h.as_str()));
        }
        for row in &table.rows {
            for (i, cell) in row.iter().enumerate() {
                col_widths[i] = col_widths[i].max(UnicodeWidthStr::width(cell.as_str()));
            }
        }
        for w in &mut col_widths {
            if *w == 0 {
                *w = 1;
            }
        }

        let sep_total = col_count.saturating_sub(1) * 3; // " │ "
        let table_width: usize = col_widths.iter().sum::<usize>() + sep_total;

        if table_width <= self.max_width {
            // Compact multi-column table fits comfortably within terminal width.
            if !table.headers.is_empty() {
                let mut spans = Vec::new();
                for (i, w) in col_widths.iter().enumerate() {
                    if i > 0 {
                        spans.push(Span::styled(" │ ", self.palette.table_border));
                    }
                    let text = table.headers.get(i).map(String::as_str).unwrap_or("");
                    let pad = w.saturating_sub(UnicodeWidthStr::width(text));
                    spans.push(Span::styled(
                        format!("{text}{}", " ".repeat(pad)),
                        self.palette.table_header,
                    ));
                }
                self.lines.push(Line::from(spans));

                let mut sep_spans = Vec::new();
                for (i, w) in col_widths.iter().enumerate() {
                    if i > 0 {
                        sep_spans.push(Span::styled("─┼─", self.palette.table_border));
                    }
                    sep_spans.push(Span::styled("─".repeat(*w), self.palette.table_border));
                }
                self.lines.push(Line::from(sep_spans));
            }

            for row in &table.rows {
                let mut spans = Vec::new();
                for (i, w) in col_widths.iter().enumerate() {
                    if i > 0 {
                        spans.push(Span::styled(" │ ", self.palette.table_border));
                    }
                    let text = row.get(i).map(String::as_str).unwrap_or("");
                    let pad = w.saturating_sub(UnicodeWidthStr::width(text));
                    spans.push(Span::styled(
                        format!("{text}{}", " ".repeat(pad)),
                        self.palette.text,
                    ));
                }
                self.lines.push(Line::from(spans));
            }
        } else {
            // Narrow mode: expand each row sequentially into ordered `Header: Value` entries,
            // wrapping every field cleanly within `max_width`.
            for (row_idx, row) in table.rows.iter().enumerate() {
                if row_idx > 0 {
                    let rule = "─".repeat(self.max_width.min(16));
                    self.lines
                        .push(Line::from(Span::styled(rule, self.palette.table_border)));
                }
                for col_idx in 0..col_count {
                    let header = table.headers.get(col_idx).map(String::as_str).unwrap_or("");
                    let value = row.get(col_idx).map(String::as_str).unwrap_or("");
                    let mut chunks = Vec::new();
                    if !header.is_empty() {
                        chunks.push(StyledChunk {
                            text: format!("{header}: "),
                            style: self.palette.table_header,
                        });
                    }
                    chunks.push(StyledChunk {
                        text: value.to_owned(),
                        style: self.palette.text,
                    });
                    let wrapped = wrap_styled_chunks(&chunks, self.max_width, &[], &[]);
                    self.lines.extend(wrapped);
                }
            }
            // Header-only table with zero data rows still preserves headers in narrow mode.
            if table.rows.is_empty() {
                for header in &table.headers {
                    let chunks = vec![StyledChunk {
                        text: header.clone(),
                        style: self.palette.table_header,
                    }];
                    self.lines
                        .extend(wrap_styled_chunks(&chunks, self.max_width, &[], &[]));
                }
            }
        }
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        self.flush_inline(true);
        if self.in_code_block && !self.code_buf.is_empty() {
            let lang = std::mem::take(&mut self.code_lang);
            let code = std::mem::take(&mut self.code_buf);
            self.in_code_block = false;
            self.render_code_block(&lang, &code);
        }
        while self
            .lines
            .last()
            .is_some_and(|l| l.spans.iter().all(|s| s.content.is_empty()))
        {
            self.lines.pop();
        }
        self.lines
    }
}

fn clamp_prefix_spans(spans: Vec<Span<'static>>, max_prefix_width: usize) -> Vec<Span<'static>> {
    if max_prefix_width == 0 {
        return Vec::new();
    }
    let total: usize = spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    if total <= max_prefix_width {
        return spans;
    }
    let mut out = Vec::new();
    let mut used = 0usize;
    for span in spans {
        let mut kept = String::new();
        for g in span.content.graphemes(true) {
            let gw = UnicodeWidthStr::width(g);
            if used + gw > max_prefix_width {
                break;
            }
            kept.push_str(g);
            used += gw;
        }
        if !kept.is_empty() {
            out.push(Span::styled(kept, span.style));
        }
        if used >= max_prefix_width {
            break;
        }
    }
    out
}

fn wrap_styled_chunks(
    chunks: &[StyledChunk],
    max_width: usize,
    first_prefix: &[Span<'static>],
    cont_prefix: &[Span<'static>],
) -> Vec<Line<'static>> {
    if max_width == 0 {
        return Vec::new();
    }

    let first_prefix_w: usize = first_prefix
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();
    let cont_prefix_w: usize = cont_prefix
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum();

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = first_prefix.to_vec();
    let mut cur_width = first_prefix_w;
    let mut has_body_on_line = false;

    let push_grapheme = |spans: &mut Vec<Span<'static>>, text: &str, style: Style| {
        if let Some(last) = spans.last_mut()
            && last.style == style
        {
            let mut owned = last.content.to_string();
            owned.push_str(text);
            last.content = owned.into();
        } else {
            spans.push(Span::styled(text.to_owned(), style));
        }
    };

    let start_continuation = |lines: &mut Vec<Line<'static>>,
                              cur_spans: &mut Vec<Span<'static>>,
                              cur_width: &mut usize,
                              has_body: &mut bool| {
        lines.push(Line::from(std::mem::take(cur_spans)));
        *cur_spans = cont_prefix.to_vec();
        *cur_width = cont_prefix_w;
        *has_body = false;
    };

    // Tokenize into words/whitespace runs while preserving styles so prose wraps at word
    // boundaries when possible and long tokens (URLs, CJK, code) wrap cleanly by grapheme cluster.
    for chunk in chunks {
        for token in split_preserve_whitespace(&chunk.text) {
            let is_ws = token.chars().all(char::is_whitespace);
            let token_w = UnicodeWidthStr::width(token);

            if is_ws {
                // Avoid leading spaces right after an automatic soft wrap, and never emit a
                // blank prefix-only line when leading whitespace exceeds a narrow width.
                if !has_body_on_line && !lines.is_empty() {
                    continue;
                }
                if cur_width + token_w <= max_width {
                    push_grapheme(&mut cur_spans, token, chunk.style);
                    cur_width += token_w;
                    has_body_on_line = true;
                } else if has_body_on_line {
                    start_continuation(
                        &mut lines,
                        &mut cur_spans,
                        &mut cur_width,
                        &mut has_body_on_line,
                    );
                }
                continue;
            }

            let avail_current = max_width.saturating_sub(cur_width);
            if token_w <= avail_current {
                push_grapheme(&mut cur_spans, token, chunk.style);
                cur_width += token_w;
                has_body_on_line = true;
                continue;
            }

            let avail_cont = max_width.saturating_sub(cont_prefix_w);
            if has_body_on_line && token_w <= avail_cont {
                start_continuation(
                    &mut lines,
                    &mut cur_spans,
                    &mut cur_width,
                    &mut has_body_on_line,
                );
                push_grapheme(&mut cur_spans, token, chunk.style);
                cur_width += token_w;
                has_body_on_line = true;
                continue;
            }

            // Grapheme-cluster wrap for long unbroken tokens (URLs, CJK runs, wide clusters).
            for g in token.graphemes(true) {
                let gw = UnicodeWidthStr::width(g);
                let current_cap = max_width.saturating_sub(if lines.is_empty() {
                    first_prefix_w
                } else {
                    cont_prefix_w
                });
                let next_cap = max_width.saturating_sub(cont_prefix_w);
                let fits_here = cur_width + gw <= max_width;
                let fits_next = has_body_on_line && gw <= next_cap;

                if !fits_here && !fits_next && gw > current_cap.max(next_cap) {
                    // Single grapheme wider than the entire available line (e.g. CJK/emoji at width=1):
                    // emit single-cell `?` fallback without splitting UTF-8 or overflowing.
                    if cur_width + 1 > max_width && has_body_on_line {
                        start_continuation(
                            &mut lines,
                            &mut cur_spans,
                            &mut cur_width,
                            &mut has_body_on_line,
                        );
                    }
                    if cur_width < max_width {
                        push_grapheme(&mut cur_spans, "?", chunk.style);
                        cur_width += 1;
                        has_body_on_line = true;
                    }
                    continue;
                }

                if !fits_here && has_body_on_line {
                    start_continuation(
                        &mut lines,
                        &mut cur_spans,
                        &mut cur_width,
                        &mut has_body_on_line,
                    );
                }
                if cur_width + gw > max_width {
                    if cur_width < max_width {
                        push_grapheme(&mut cur_spans, "?", chunk.style);
                        cur_width += 1;
                        has_body_on_line = true;
                    }
                    continue;
                }
                push_grapheme(&mut cur_spans, g, chunk.style);
                cur_width += gw;
                has_body_on_line = true;
            }
        }
    }

    if has_body_on_line || lines.is_empty() {
        lines.push(Line::from(cur_spans));
    }
    lines
}

fn split_preserve_whitespace(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_ws: Option<bool> = None;
    for (idx, ch) in s.char_indices() {
        let ws = ch.is_whitespace();
        match in_ws {
            None => in_ws = Some(ws),
            Some(prev) if prev != ws => {
                out.push(&s[start..idx]);
                start = idx;
                in_ws = Some(ws);
            }
            _ => {}
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

// ---------------------------------------------------------------------------
// Lightweight pure-Rust lexical highlighter (Scheme A: zero external crates)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Language {
    Rust,
    Go,
    Json,
    Bash,
    Toml,
    Python,
    JavaScript,
    TypeScript,
    Diff,
    Plain,
}

impl Language {
    fn from_tag(tag: &str) -> Self {
        match tag.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" => Self::Rust,
            "go" | "golang" => Self::Go,
            "json" | "jsonc" => Self::Json,
            "bash" | "sh" | "shell" | "zsh" => Self::Bash,
            "toml" => Self::Toml,
            "python" | "py" => Self::Python,
            "js" | "javascript" | "jsx" => Self::JavaScript,
            "ts" | "typescript" | "tsx" => Self::TypeScript,
            "diff" | "patch" => Self::Diff,
            _ => Self::Plain,
        }
    }

    fn line_comment_prefix(self) -> Option<&'static str> {
        match self {
            Self::Rust | Self::Go | Self::JavaScript | Self::TypeScript => Some("//"),
            Self::Bash | Self::Toml | Self::Python => Some("#"),
            Self::Json | Self::Diff | Self::Plain => None,
        }
    }

    fn is_keyword(self, word: &str) -> bool {
        match self {
            Self::Rust => matches!(
                word,
                "fn" | "let"
                    | "mut"
                    | "pub"
                    | "struct"
                    | "enum"
                    | "impl"
                    | "trait"
                    | "for"
                    | "in"
                    | "while"
                    | "loop"
                    | "if"
                    | "else"
                    | "match"
                    | "return"
                    | "async"
                    | "await"
                    | "use"
                    | "mod"
                    | "const"
                    | "static"
                    | "type"
                    | "where"
                    | "true"
                    | "false"
                    | "self"
                    | "Self"
                    | "crate"
                    | "super"
            ),
            Self::Go => matches!(
                word,
                "func"
                    | "package"
                    | "import"
                    | "type"
                    | "struct"
                    | "interface"
                    | "var"
                    | "const"
                    | "if"
                    | "else"
                    | "for"
                    | "range"
                    | "switch"
                    | "case"
                    | "default"
                    | "return"
                    | "defer"
                    | "go"
                    | "chan"
                    | "select"
                    | "map"
                    | "true"
                    | "false"
                    | "nil"
            ),
            Self::Json => matches!(word, "true" | "false" | "null"),
            Self::Bash => matches!(
                word,
                "if" | "then"
                    | "else"
                    | "elif"
                    | "fi"
                    | "for"
                    | "in"
                    | "do"
                    | "done"
                    | "while"
                    | "case"
                    | "esac"
                    | "function"
                    | "export"
                    | "local"
                    | "return"
                    | "set"
                    | "echo"
                    | "exit"
            ),
            Self::Toml => matches!(word, "true" | "false"),
            Self::Python => matches!(
                word,
                "def"
                    | "class"
                    | "import"
                    | "from"
                    | "as"
                    | "if"
                    | "elif"
                    | "else"
                    | "for"
                    | "in"
                    | "while"
                    | "return"
                    | "yield"
                    | "with"
                    | "try"
                    | "except"
                    | "finally"
                    | "async"
                    | "await"
                    | "None"
                    | "True"
                    | "False"
                    | "and"
                    | "or"
                    | "not"
            ),
            Self::JavaScript => matches!(
                word,
                "function"
                    | "const"
                    | "let"
                    | "var"
                    | "if"
                    | "else"
                    | "for"
                    | "while"
                    | "return"
                    | "import"
                    | "export"
                    | "from"
                    | "class"
                    | "new"
                    | "async"
                    | "await"
                    | "try"
                    | "catch"
                    | "true"
                    | "false"
                    | "null"
                    | "undefined"
            ),
            Self::TypeScript => matches!(
                word,
                "function"
                    | "const"
                    | "let"
                    | "var"
                    | "if"
                    | "else"
                    | "for"
                    | "while"
                    | "return"
                    | "import"
                    | "export"
                    | "from"
                    | "class"
                    | "new"
                    | "async"
                    | "await"
                    | "try"
                    | "catch"
                    | "interface"
                    | "type"
                    | "enum"
                    | "readonly"
                    | "public"
                    | "private"
                    | "true"
                    | "false"
                    | "null"
                    | "undefined"
            ),
            Self::Diff | Self::Plain => false,
        }
    }
}

fn highlight_code_line(lang: Language, line: &str, p: &MarkdownPalette) -> Vec<StyledChunk> {
    if line.is_empty() {
        return Vec::new();
    }

    if lang == Language::Diff {
        let style = if line.starts_with("@@")
            || line.starts_with("+++")
            || line.starts_with("---")
            || line.starts_with("diff ")
            || line.starts_with("index ")
        {
            p.diff_hunk
        } else if line.starts_with('+') {
            p.diff_add
        } else if line.starts_with('-') {
            p.diff_remove
        } else {
            p.code_plain
        };
        return vec![StyledChunk {
            text: line.to_owned(),
            style,
        }];
    }

    if lang == Language::Plain {
        return vec![StyledChunk {
            text: line.to_owned(),
            style: p.code_plain,
        }];
    }

    // TOML section header `[section]`
    if lang == Language::Toml && line.trim_start().starts_with('[') {
        let trimmed = line.trim();
        if trimmed.ends_with(']') {
            return vec![StyledChunk {
                text: line.to_owned(),
                style: p.code_keyword,
            }];
        }
    }

    let bytes = line.as_bytes();
    let comment_prefix = lang.line_comment_prefix();
    let mut chunks = Vec::new();
    let mut i = 0usize;

    let push = |chunks: &mut Vec<StyledChunk>, text: &str, style: Style| {
        if text.is_empty() {
            return;
        }
        if let Some(last) = chunks.last_mut()
            && last.style == style
        {
            last.text.push_str(text);
        } else {
            chunks.push(StyledChunk {
                text: text.to_owned(),
                style,
            });
        }
    };

    while i < bytes.len() {
        if let Some(prefix) = comment_prefix
            && line[i..].starts_with(prefix)
        {
            push(&mut chunks, &line[i..], p.code_comment);
            break;
        }

        let b = bytes[i];
        // Rust raw string literals: r"...", r#"..."#, br"...", br#"..."#
        if lang == Language::Rust
            && (b == b'r' || (b == b'b' && bytes.get(i + 1) == Some(&b'r')))
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let prefix_len = if b == b'b' { 2 } else { 1 };
            let mut j = i + prefix_len;
            let mut hashes = 0usize;
            while j < bytes.len() && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                let start = i;
                j += 1;
                while j < bytes.len() {
                    if bytes[j] == b'"' {
                        let mut matched = 0usize;
                        while matched < hashes && bytes.get(j + 1 + matched) == Some(&b'#') {
                            matched += 1;
                        }
                        if matched == hashes {
                            j += 1 + hashes;
                            break;
                        }
                    }
                    j += 1;
                }
                push(&mut chunks, &line[start..j], p.code_string);
                i = j;
                continue;
            }
        }

        // Rust char/byte-char literals (e.g. `'"'`, `'\''`, `b'"'`) without misclassifying lifetimes like `'a`.
        if lang == Language::Rust
            && b == b'\''
            && let Some(end) = rust_char_literal_end(line, i)
        {
            push(&mut chunks, &line[i..end], p.code_string);
            i = end;
            continue;
        }

        // Quoted string literals
        if b == b'"'
            || (b == b'\'' && lang != Language::Rust)
            || (b == b'`'
                && matches!(
                    lang,
                    Language::Go | Language::JavaScript | Language::TypeScript | Language::Bash
                ))
        {
            let quote = b;
            let allows_backslash_escape = quote != b'`'
                && !(quote == b'\'' && matches!(lang, Language::Bash | Language::Toml));
            let start = i;
            i += 1;
            while i < bytes.len() {
                if allows_backslash_escape && bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            // In JSON, a string immediately followed by ':' (ignoring whitespace) is an object key.
            let style = if lang == Language::Json && line[i..].trim_start().starts_with(':') {
                p.code_keyword
            } else {
                p.code_string
            };
            push(&mut chunks, &line[start..i], style);
            continue;
        }

        // Numeric literals (not part of an identifier)
        if b.is_ascii_digit()
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
            {
                i += 1;
            }
            push(&mut chunks, &line[start..i], p.code_number);
            continue;
        }

        // ASCII identifiers & keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let style = if lang.is_keyword(word)
                || (lang == Language::Toml && line[i..].trim_start().starts_with('='))
            {
                p.code_keyword
            } else {
                p.code_plain
            };
            push(&mut chunks, word, style);
            continue;
        }

        // Advance one UTF-8 scalar cleanly.
        let ch = line[i..].chars().next().unwrap();
        let next = i + ch.len_utf8();
        push(&mut chunks, &line[i..next], p.code_plain);
        i = next;
    }

    chunks
}

fn rust_char_literal_end(line: &str, quote_pos: usize) -> Option<usize> {
    let rest = &line[quote_pos + 1..];
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if first == '\'' {
        return None;
    }
    if first == '\\' {
        let (_, esc) = chars.next()?;
        if esc == 'u' {
            let (_, open) = chars.next()?;
            if open != '{' {
                return None;
            }
            for (_, ch) in chars.by_ref() {
                if ch == '}' {
                    let (end_idx, close) = chars.next()?;
                    return (close == '\'').then_some(quote_pos + 1 + end_idx + 1);
                }
                if !ch.is_ascii_hexdigit() && ch != '_' {
                    return None;
                }
            }
            return None;
        }
        if esc == 'x' {
            let _ = chars.next()?;
            let _ = chars.next()?;
        }
        let (end_idx, close) = chars.next()?;
        return (close == '\'').then_some(quote_pos + 1 + end_idx + 1);
    }
    let (end_idx, close) = chars.next()?;
    (close == '\'').then_some(quote_pos + 1 + end_idx + 1)
}
