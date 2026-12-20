use std::{
    collections::HashMap,
    io::{self, Write},
};

use arbitrate_agent::TOOL_ERROR_PREFIX;
use arbitrate_core::types::Message;
use crossterm::{
    Command,
    style::{Color, ContentStyle, PrintStyledContent},
};
use ratatui::{
    style::{Color as TuiColor, Modifier},
    text::Line,
};

use crate::{markdown::ThemeKind, render::Block};

pub fn replay_lines(history: &[Message], width: u16, theme: ThemeKind) -> Vec<Line<'static>> {
    let width = if width == 0 { 80 } else { width };
    let mut lines = Vec::new();
    let mut calls = HashMap::new();
    for message in history {
        let block = match message.role.as_str() {
            "user" => {
                calls.clear();
                Block::User(message.content.clone())
            }
            "assistant" => {
                calls.clear();
                calls.extend(
                    message
                        .tool_calls
                        .iter()
                        .map(|call| (call.id.as_str(), call)),
                );
                Block::Assistant {
                    text: message.content.clone(),
                    reasoning: String::new(),
                    continued: false,
                }
            }
            "tool" => {
                let Some(call) = calls.get(message.tool_call_id.as_str()) else {
                    continue;
                };
                let error = message.content.strip_prefix(TOOL_ERROR_PREFIX);
                Block::Tool {
                    streamed_bytes: 0,
                    name: call.name.clone(),
                    args: call.arguments.clone(),
                    result: error.map_or_else(|| message.content.clone(), |_| String::new()),
                    error: error.map(str::to_owned),
                    elapsed: None,
                    tokens: None,
                }
            }
            _ => continue,
        };
        lines.extend(block.lines(width, theme));
    }
    lines
}

pub fn write_replay(
    history: &[Message],
    width: u16,
    theme: ThemeKind,
    output: &mut impl Write,
) -> io::Result<()> {
    let lines = replay_lines(history, width, theme);
    if lines.is_empty() {
        return Ok(());
    }
    let mut buffer = String::new();
    for line in lines {
        for span in line.spans {
            let style = line.style.patch(span.style);
            let mut terminal_style = ContentStyle {
                foreground_color: style.fg.map(convert_color),
                background_color: style.bg.map(convert_color),
                ..ContentStyle::default()
            };
            for (modifier, attr) in [
                (Modifier::BOLD, crossterm::style::Attribute::Bold),
                (Modifier::ITALIC, crossterm::style::Attribute::Italic),
                (
                    Modifier::UNDERLINED,
                    crossterm::style::Attribute::Underlined,
                ),
                (Modifier::DIM, crossterm::style::Attribute::Dim),
                (
                    Modifier::CROSSED_OUT,
                    crossterm::style::Attribute::CrossedOut,
                ),
            ] {
                if style.add_modifier.contains(modifier) {
                    terminal_style.attributes.set(attr);
                }
            }
            PrintStyledContent(terminal_style.apply(span.content))
                .write_ansi(&mut buffer)
                .map_err(io::Error::other)?;
        }
        buffer.push('\n');
    }
    output.write_all(buffer.as_bytes())?;
    output.flush()
}

fn convert_color(color: TuiColor) -> Color {
    match color {
        TuiColor::Reset => Color::Reset,
        TuiColor::Black => Color::Black,
        TuiColor::Red => Color::DarkRed,
        TuiColor::Green => Color::DarkGreen,
        TuiColor::Yellow => Color::DarkYellow,
        TuiColor::Blue => Color::DarkBlue,
        TuiColor::Magenta => Color::DarkMagenta,
        TuiColor::Cyan => Color::DarkCyan,
        TuiColor::Gray => Color::Grey,
        TuiColor::DarkGray => Color::DarkGrey,
        TuiColor::LightRed => Color::Red,
        TuiColor::LightGreen => Color::Green,
        TuiColor::LightYellow => Color::Yellow,
        TuiColor::LightBlue => Color::Blue,
        TuiColor::LightMagenta => Color::Magenta,
        TuiColor::LightCyan => Color::Cyan,
        TuiColor::White => Color::White,
        TuiColor::Indexed(index) => Color::AnsiValue(index),
        TuiColor::Rgb(r, g, b) => Color::Rgb { r, g, b },
    }
}
