use std::time::Duration;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::markdown::{ThemeKind, render_markdown};
use crate::styles::Palette;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    User(String),
    Assistant {
        text: String,
        reasoning: String,
        continued: bool,
    },
    Tool {
        name: String,
        args: String,
        result: String,
        streamed_bytes: usize,
        error: Option<String>,
        elapsed: Option<Duration>,
        tokens: Option<u64>,
    },
    ToolChunk {
        name: String,
        text: String,
    },
    Output(String),
    Notice(String),
    Error(String),
}

impl Block {
    pub fn lines(&self, width: u16, theme: ThemeKind) -> Vec<Line<'static>> {
        let palette = Palette::for_theme(theme);
        match self {
            Self::User(text) => render_user_block(text, width, theme),
            Self::Assistant {
                text,
                reasoning,
                continued,
            } => render_assistant_block(text, reasoning, *continued, width, theme),
            Self::Tool {
                name,
                args,
                result,
                streamed_bytes,
                error,
                elapsed,
                tokens,
            } => render_tool_result_line(
                name,
                args,
                result,
                *streamed_bytes,
                error.as_deref(),
                *elapsed,
                *tokens,
                width,
                theme,
            ),
            Self::ToolChunk { name, text } => {
                let mut lines =
                    plain_lines(&format!("  ↳ {}", sanitize(name)), width, palette.tool);
                lines.extend(render_markdown(&sanitize(text), width, theme));
                lines
            }
            Self::Output(text) => plain_lines(text, width, palette.text),
            Self::Notice(text) => plain_lines(text, width, palette.muted),
            Self::Error(text) => plain_lines(text, width, palette.error),
        }
    }
}

/// Remove terminal escape sequences and control characters before laying out external text.
pub fn sanitize(text: &str) -> String {
    let mut chars = text.chars().peekable();
    let mut result = String::with_capacity(text.len());
    while let Some(ch) = chars.next() {
        let introducer = if ch == '\x1b' {
            chars.next().unwrap_or(ch)
        } else {
            ch
        };
        match (ch, introducer) {
            ('\x1b', '[') | ('\u{9b}', _) => {
                while let Some(&next) = chars.peek() {
                    if !(' '..='~').contains(&next) {
                        break;
                    }
                    chars.next();
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            ('\x1b', ']' | 'P' | 'X' | '^' | '_')
            | ('\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}', _) => {
                while let Some(next) = chars.next() {
                    if matches!(next, '\x07' | '\u{9c}')
                        || (next == '\x1b' && chars.next_if_eq(&'\\').is_some())
                    {
                        break;
                    }
                }
            }
            ('\x1b', ' '..='/') => {
                while chars.next_if(|next| (' '..='/').contains(next)).is_some() {}
                chars.next_if(|next| ('0'..='~').contains(next));
            }
            ('\n', _) => result.push(ch),
            ('\t', _) => result.push(' '),
            _ if !ch.is_control() => result.push(ch),
            _ => {}
        }
    }
    result
}

fn wrap_spans(spans: impl IntoIterator<Item = Span<'static>>, width: u16) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let width = usize::from(width);
    let mut lines = Vec::new();
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for span in spans {
        for cluster in span.content.graphemes(true) {
            let size = UnicodeWidthStr::width(cluster);
            let (cluster, size) = if size > width {
                ("?", 1)
            } else {
                (cluster, size)
            };
            if used + size > width {
                lines.push(Line::from(std::mem::take(&mut row)));
                used = 0;
            }
            if let Some(last) = row.last_mut().filter(|last| last.style == span.style) {
                last.content.to_mut().push_str(cluster);
            } else {
                row.push(Span::styled(cluster.to_owned(), span.style));
            }
            used += size;
        }
    }
    lines.push(Line::from(row));
    lines
}

pub fn plain_lines(text: &str, width: u16, style: Style) -> Vec<Line<'static>> {
    sanitize(text)
        .split('\n')
        .flat_map(|line| wrap_spans([Span::styled(line.to_owned(), style)], width))
        .collect()
}

pub fn render_user_block(text: &str, width: u16, theme: ThemeKind) -> Vec<Line<'static>> {
    let palette = Palette::for_theme(theme);
    let mut lines = plain_lines("▌ you", width, palette.user.add_modifier(Modifier::BOLD));
    for mut source in sanitize(text).split('\n') {
        let mut spans = Vec::new();
        if source.starts_with("[image: ") || source.starts_with("[file: ") {
            spans.push(Span::styled(source.to_owned(), palette.muted));
        } else {
            while let Some(at) = source.find('@') {
                spans.push(Span::styled(source[..at].to_owned(), palette.user));
                source = &source[at..];
                let end = source[1..]
                    .find(|ch: char| !(ch.is_alphanumeric() || "_.-/".contains(ch)))
                    .map_or(source.len(), |end| end + 1);
                let style = if end == 1 {
                    palette.user
                } else {
                    palette.accent
                };
                spans.push(Span::styled(source[..end].to_owned(), style));
                source = &source[end..];
            }
            spans.push(Span::styled(source.to_owned(), palette.user));
        }
        let indent = if width > 2 { 2 } else { 0 };
        lines.extend(
            wrap_spans(spans, width - indent)
                .into_iter()
                .map(|mut line| {
                    if indent != 0 {
                        line.spans.insert(0, Span::raw("  "));
                    }
                    line
                }),
        );
    }
    lines
}

pub fn render_assistant_block(
    text: &str,
    reasoning: &str,
    continued: bool,
    width: u16,
    theme: ThemeKind,
) -> Vec<Line<'static>> {
    let text = sanitize(text);
    if text.is_empty() {
        return if continued {
            render_reasoning(reasoning, width, theme, None)
        } else {
            Vec::new()
        };
    }
    let palette = Palette::for_theme(theme);
    let label = if continued {
        "▸ arbitrate (续)"
    } else {
        "▸ arbitrate"
    };
    let mut lines = plain_lines(label, width, palette.accent.add_modifier(Modifier::BOLD));
    lines.extend(
        render_markdown(&text, width, theme)
            .into_iter()
            .map(|mut line| {
                let markdown_text = crate::markdown::MarkdownPalette::for_theme(theme).text.fg;
                for span in &mut line.spans {
                    if span.style.fg == markdown_text || span.style.fg.is_none() {
                        span.style = span.style.patch(palette.text);
                    }
                }
                line
            }),
    );
    lines.extend(render_reasoning(reasoning, width, theme, None));
    lines
}

pub fn render_reasoning(
    text: &str,
    width: u16,
    theme: ThemeKind,
    chunk_threshold: Option<usize>,
) -> Vec<Line<'static>> {
    if text.is_empty() || width == 0 {
        return Vec::new();
    }
    let style = Palette::for_theme(theme).reasoning;
    let mut lines = plain_lines("▸ reasoning", width, style);
    let indent = if width > 2 { 2 } else { 0 };
    let mut body = plain_lines(text, width - indent, style);
    if let Some(max) = chunk_threshold
        .map(|threshold| threshold.saturating_sub(4).max(3))
        .filter(|max| body.len() > *max)
    {
        body.drain(..body.len() - max + 1);
        body.insert(
            0,
            truncate_line("… (earlier reasoning folded)", width - indent, style),
        );
    }
    lines.extend(body.into_iter().map(|mut line| {
        if indent != 0 {
            line.spans.insert(0, Span::styled("│ ", style));
        }
        line
    }));
    lines
}

pub fn truncate_line(text: &str, width: u16, style: Style) -> Line<'static> {
    let text = sanitize(text).replace('\n', " ");
    let mut used = 0;
    let mut result = String::new();
    let width = usize::from(width);
    let limit = if UnicodeWidthStr::width(text.as_str()) > width {
        width.saturating_sub(1)
    } else {
        width
    };
    for cluster in text.graphemes(true) {
        used += UnicodeWidthStr::width(cluster);
        if used > limit {
            break;
        }
        result.push_str(cluster);
    }
    if limit < width {
        result.push('…');
    }
    Line::styled(result, style)
}

pub fn tool_label(name: &str, args: &str) -> String {
    if name == "Skill" {
        let args = serde_json::from_str::<serde_json::Value>(args).ok();
        let skill = args
            .as_ref()
            .and_then(|value| value.get("name"))
            .and_then(serde_json::Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or("?");
        return format!("  ✦ skill: {skill}");
    }
    let arguments = sanitize(&args.replace("\r\n", " ").replace('\r', " ")).replace('\n', " ");
    let mut chars = arguments.chars();
    let mut summary: String = chars.by_ref().take(80).collect();
    if chars.next().is_some() {
        summary.push('…');
    }
    format!("  ↳ {}({summary})", sanitize(name).replace('\n', " "))
}

pub fn format_duration(duration: Duration) -> Option<String> {
    if duration < Duration::from_millis(100) {
        return None;
    }
    if duration < Duration::from_secs(1) {
        return Some(format!("{:.1}s", duration.as_secs_f64()));
    }
    let secs = duration.as_secs();
    Some(if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m{}s", secs / 60, secs % 60)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn render_tool_result_line(
    name: &str,
    args: &str,
    result: &str,
    streamed_bytes: usize,
    error: Option<&str>,
    elapsed: Option<Duration>,
    tokens: Option<u64>,
    width: u16,
    theme: ThemeKind,
) -> Vec<Line<'static>> {
    let palette = Palette::for_theme(theme);
    let mut style = if error.is_some() {
        palette.error
    } else {
        palette.tool
    };
    if name == "Skill" {
        style = if error.is_some() {
            style
        } else {
            palette.accent
        }
        .add_modifier(Modifier::BOLD);
    }
    let mut head = tool_label(name, args);
    if let Some(error) = error {
        head.push_str(" → ERROR: ");
        head.push_str(error);
        let mut lines = diff_lines(&head, width, palette, Some(style), false);
        if error != result {
            lines.extend(diff_lines(result, width, palette, None, false));
        }
        return lines;
    }
    head.push_str(&format!(" → {} bytes", result.len() + streamed_bytes));
    if let Some(duration) = elapsed.and_then(format_duration) {
        head.push_str(&format!(" · {duration}"));
    }
    if let Some(tokens) = tokens.filter(|count| *count > 0) {
        head.push_str(&format!(" · completion {tokens}"));
    }
    let mut lines = plain_lines(&head, width, style);
    lines.extend(diff_lines(result, width, palette, None, true));
    lines
}

fn diff_lines(
    text: &str,
    width: u16,
    palette: Palette,
    plain: Option<Style>,
    first_only: bool,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut fence = None;
    let text = sanitize(text);
    for line in text.split('\n') {
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next().filter(|ch| matches!(ch, '`' | '~'));
        let count = marker.map_or(0, |marker| {
            trimmed.chars().take_while(|ch| *ch == marker).count()
        });
        let rest = trimmed.get(count..).unwrap_or_default().trim();
        if let Some((delimiter, len)) = fence {
            if marker == Some(delimiter) && count >= len && rest.is_empty() {
                fence = None;
                if first_only {
                    break;
                }
                continue;
            }
            let style = if line.starts_with("+++") || line.starts_with("---") {
                palette.muted
            } else if line.starts_with('+') {
                palette.success
            } else if line.starts_with('-') {
                palette.error
            } else {
                palette.muted
            };
            lines.extend(plain_lines(line, width, style));
        } else if count >= 3 && rest == "diff" {
            fence = marker.map(|marker| (marker, count));
        } else if let Some(plain) = plain {
            lines.extend(plain_lines(line, width, plain));
        }
    }
    lines
}
