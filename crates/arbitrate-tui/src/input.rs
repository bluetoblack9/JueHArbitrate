//! Grapheme-aware prompt editing and paste metadata.

use std::{ops::Range, path::PathBuf};

use crossterm::event::{KeyCode as Code, KeyEvent, KeyEventKind, KeyModifiers as Mods};
use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::keynorm::canonical;

const PROMPT: &str = "▌ ";
const IMAGE: &str = "📋 image — press Enter to send";
const HEIGHT: usize = 3;

type Images = Vec<(Range<usize>, PathBuf)>;

#[derive(Clone)]
struct Marker {
    range: Range<usize>,
    body: String,
    images: Images,
    image: bool,
}

/// Prompt text, insertion position and submitted prompt history.
#[derive(Clone, Default)]
pub struct Editor {
    text: String,
    cursor: usize,
    markers: Vec<Marker>,
    history: Vec<(String, Images)>,
    browsing: Option<(usize, String)>,
    column: Option<u16>,
}

impl Editor {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn set(&mut self, text: String) {
        self.browsing = None;
        self.set_text(text);
    }

    fn set_text(&mut self, text: String) {
        self.cursor = text.len();
        self.text = text;
        self.markers.clear();
        self.column = None;
    }

    pub fn replace(&mut self, range: Range<usize>, value: &str) {
        if range.is_empty() && value.is_empty() {
            return;
        }
        let end = range.start + value.len();
        self.markers.retain_mut(|marker| {
            if range.end <= marker.range.start {
                marker.range =
                    (marker.range.start - range.end + end)..(marker.range.end - range.end + end);
                true
            } else {
                range.start >= marker.range.end
            }
        });
        self.text.replace_range(range, value);
        self.cursor = self
            .text
            .grapheme_indices(true)
            .map(|(offset, _)| offset)
            .find(|offset| *offset >= end)
            .unwrap_or(self.text.len());
        self.column = None;
    }

    pub fn remember(&mut self, text: String) {
        self.remember_with_images(text, Vec::new());
    }

    pub fn remember_with_images(&mut self, text: String, images: Images) {
        self.history.push((text, images));
        self.browsing = None;
    }

    fn recall(&mut self, index: usize) {
        let (text, images) = self.history[index].clone();
        self.set_text(text);
        for (range, path) in images {
            let body = self.text[range.clone()].to_owned();
            self.insert_marker(Marker {
                range,
                images: vec![(0..body.len(), path)],
                body,
                image: false,
            });
        }
    }

    pub fn history_up(&mut self) -> bool {
        let index = if let Some((index, _)) = self.browsing {
            index.saturating_sub(1)
        } else {
            if self.history.is_empty() || !self.text.trim().is_empty() {
                return false;
            }
            let index = self.history.len() - 1;
            self.browsing = Some((index, self.text.clone()));
            index
        };
        if let Some((position, _)) = &mut self.browsing {
            *position = index;
        }
        self.recall(index);
        true
    }

    pub fn history_down(&mut self) -> bool {
        let Some((index, draft)) = self.browsing.take() else {
            return false;
        };
        let index = index + 1;
        if index < self.history.len() {
            self.recall(index);
            self.browsing = Some((index, draft));
        } else {
            self.set_text(draft);
        }
        true
    }

    pub fn paste(&mut self, text: &str) {
        self.paste_at(self.cursor, text);
    }

    pub fn paste_at(&mut self, at: usize, text: &str) {
        if !text.is_empty() {
            self.replace(at..at, &text.replace("\r\n", "\n").replace('\r', "\n"));
            self.fold();
        }
    }

    pub fn legacy_newline(&mut self) {
        self.paste("\n");
    }

    pub fn image(&mut self, path: PathBuf) {
        self.image_at(self.cursor, path);
    }

    pub fn image_at(&mut self, at: usize, path: PathBuf) {
        let body = format!("@{}", path.display());
        let end = body.len();
        self.replace(at..at, IMAGE);
        self.insert_marker(Marker {
            range: at..at + IMAGE.len(),
            body,
            images: vec![(0..end, path)],
            image: true,
        });
    }

    fn insert_marker(&mut self, marker: Marker) {
        let index = self
            .markers
            .partition_point(|item| item.range.start < marker.range.start);
        self.markers.insert(index, marker);
    }

    fn fold(&mut self) {
        let (body, images) = self.expanded();
        let count = body
            .trim_end_matches('\n')
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1;
        if count > HEIGHT {
            self.set_text(format!("📋 pasted {count} lines — press Enter to send"));
            self.markers.push(Marker {
                range: 0..self.text.len(),
                body,
                images,
                image: false,
            });
        }
    }

    pub fn expanded(&self) -> (String, Images) {
        let mut text = String::new();
        let mut images = Vec::new();
        let mut from = 0;
        for marker in &self.markers {
            text.push_str(&self.text[from..marker.range.start]);
            let start = text.len();
            text.push_str(&marker.body);
            images.extend(
                marker
                    .images
                    .iter()
                    .map(|(range, path)| (range.start + start..range.end + start, path.clone())),
            );
            from = marker.range.end;
        }
        text.push_str(&self.text[from..]);
        (text, images)
    }

    pub fn key(&mut self, key: KeyEvent, width: u16) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        let key = canonical(key);
        let previous = self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(offset, _)| offset);
        let next = self.cursor
            + self.text[self.cursor..]
                .graphemes(true)
                .next()
                .map_or(0, str::len);
        let start = self.text[..self.cursor].rfind('\n').map_or(0, |at| at + 1);
        let end = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |at| self.cursor + at);
        if matches!(key.code, Code::Up | Code::Down) && key.modifiers.is_empty() {
            self.vertical(key.code, width);
            return;
        }
        self.column = None;
        match (key.code, key.modifiers) {
            (Code::Left, Mods::NONE) | (Code::Char('b'), Mods::CONTROL) => self.cursor = previous,
            (Code::Right, Mods::NONE) | (Code::Char('f'), Mods::CONTROL) => self.cursor = next,
            (Code::Home, Mods::CONTROL) | (Code::Char('a'), Mods::CONTROL) => self.cursor = start,
            (Code::End, Mods::CONTROL) | (Code::Char('e'), Mods::CONTROL) => self.cursor = end,
            (Code::Char('u'), Mods::CONTROL) => self.replace(start..self.cursor, ""),
            (Code::Char('k'), Mods::CONTROL) => self.replace(self.cursor..end, ""),
            (Code::Char('w'), Mods::CONTROL) => {
                let before = self.text[..self.cursor].trim_end_matches(char::is_whitespace);
                let start = before.rfind(char::is_whitespace).map_or(0, |at| {
                    at + before[at..].chars().next().map_or(0, char::len_utf8)
                });
                self.replace(start..self.cursor, "");
            }
            (Code::Backspace, Mods::NONE) | (Code::Char('h'), Mods::CONTROL) => {
                let start = self
                    .markers
                    .last()
                    .filter(|marker| {
                        marker.image
                            && marker.range.end == self.cursor
                            && self.cursor == self.text.len()
                    })
                    .map_or(previous, |marker| marker.range.start);
                self.replace(start..self.cursor, "");
            }
            (Code::Delete, Mods::NONE) | (Code::Char('d'), Mods::CONTROL) => {
                self.replace(self.cursor..next, "")
            }
            (Code::Enter, Mods::SHIFT) | (Code::Char('j'), Mods::CONTROL) => {
                self.replace(self.cursor..self.cursor, "\n");
            }
            (Code::Char(value), _)
                if !value.is_control() && (key.modifiers - Mods::SHIFT).is_empty() =>
            {
                self.replace(self.cursor..self.cursor, value.encode_utf8(&mut [0; 4]));
            }
            _ => {}
        }
    }

    fn visual(&self, width: u16) -> (Vec<String>, Vec<(usize, u16, usize)>) {
        let available = usize::from(width.saturating_sub(2));
        let mut rows = vec![String::new()];
        let mut positions = Vec::new();
        let mut x = 0;
        for (offset, grapheme) in self.text.grapheme_indices(true) {
            let cells = if grapheme == "\t" {
                1
            } else {
                grapheme.width()
            };
            let fits = cells <= available;
            if grapheme != "\n" && x > 0 && x + cells > available {
                rows.push(String::new());
                x = 0;
            }
            positions.push((offset, x as u16, rows.len() - 1));
            if grapheme == "\n" {
                rows.push(String::new());
                x = 0;
            } else if fits {
                rows.last_mut()
                    .expect("visual always has a row")
                    .push_str(grapheme);
                x += cells;
            }
        }
        positions.push((self.text.len(), x as u16, rows.len() - 1));
        (rows, positions)
    }

    fn vertical(&mut self, direction: Code, width: u16) {
        let (_, positions) = self.visual(width);
        let (_, x, y) = positions
            .iter()
            .copied()
            .find(|(offset, _, _)| *offset == self.cursor)
            .expect("cursor is a grapheme boundary");
        let target = match direction {
            Code::Up => y.checked_sub(1),
            _ => y.checked_add(1),
        };
        let column = *self.column.get_or_insert(x);
        if let Some((offset, _, _)) = positions
            .iter()
            .filter(|(_, _, row)| Some(*row) == target)
            .min_by_key(|(_, x, _)| x.abs_diff(column))
        {
            self.cursor = *offset;
        }
    }

    pub fn layout(&self, width: u16) -> (Vec<Line<'static>>, u16, u16) {
        let (mut rows, positions) = self.visual(width);
        let (_, x, y) = positions
            .into_iter()
            .find(|(offset, _, _)| *offset == self.cursor)
            .expect("cursor is a grapheme boundary");
        let first = y.saturating_sub(HEIGHT - 1);
        rows.resize(rows.len().max(HEIGHT), String::new());
        let lines = rows
            .into_iter()
            .enumerate()
            .skip(first)
            .take(HEIGHT)
            .map(|(row, text)| {
                let prompt = match (width, row) {
                    (0, _) => "",
                    (1, 0) => "▌",
                    (1, _) => " ",
                    (_, 0) => PROMPT,
                    _ => "  ",
                };
                Line::from(format!("{prompt}{text}"))
            })
            .collect();
        (
            lines,
            x.saturating_add(2).min(width.saturating_sub(1)),
            (y - first) as u16,
        )
    }
}
