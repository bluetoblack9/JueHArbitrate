//! Workspace path completion and top-level slash command selection.

use std::{
    ffi::OsString,
    fs,
    ops::Range,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    style::Modifier,
    text::{Line, Span},
};

use crate::{input::Editor, markdown::ThemeKind, styles::Palette};

const SCAN_LIMIT: usize = 5_000;
const MATCH_LIMIT: usize = 20;
const WINDOW: usize = 8;

pub fn scan(root: &Path, cancelled: &AtomicBool) -> Vec<String> {
    scan_with(root, cancelled, &|dir| {
        Some(fs::read_dir(dir).ok()?.map(|entry| {
            let entry = entry.ok()?;
            Some((entry.file_name(), move || {
                entry.file_type().ok().map(|kind| kind.is_dir())
            }))
        }))
    })
}

fn scan_with<I, F>(
    root: &Path,
    cancelled: &AtomicBool,
    read: &impl Fn(&Path) -> Option<I>,
) -> Vec<String>
where
    I: Iterator<Item = Option<(OsString, F)>>,
    F: FnOnce() -> Option<bool>,
{
    let mut files = Vec::new();
    if !root.as_os_str().is_empty() {
        visit(root, root, cancelled, &mut files, read);
    }
    if cancelled.load(Ordering::Relaxed) {
        return Vec::new();
    }
    files.sort();
    if cancelled.load(Ordering::Relaxed) {
        files.clear();
    }
    files
}

fn visit<I, F>(
    root: &Path,
    dir: &Path,
    cancelled: &AtomicBool,
    files: &mut Vec<String>,
    read: &impl Fn(&Path) -> Option<I>,
) where
    I: Iterator<Item = Option<(OsString, F)>>,
    F: FnOnce() -> Option<bool>,
{
    if cancelled.load(Ordering::Relaxed) {
        return;
    }
    let Some(mut entries) = read(dir) else {
        return;
    };
    let mut visible = Vec::new();
    while !cancelled.load(Ordering::Relaxed) {
        let Some(entry) = entries.next() else {
            break;
        };
        let Some(entry) = entry else {
            continue;
        };
        let name = entry.0.to_string_lossy();
        if !name.starts_with('.')
            && !matches!(
                name.as_ref(),
                "node_modules" | "vendor" | "dist" | "build" | "target" | "__pycache__"
            )
        {
            visible.push(entry);
        }
    }
    if cancelled.load(Ordering::Relaxed) {
        return;
    }
    visible.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, kind) in visible {
        if files.len() >= SCAN_LIMIT || cancelled.load(Ordering::Relaxed) {
            return;
        }
        let Some(is_dir) = kind() else {
            continue;
        };
        let path = dir.join(name);
        if is_dir {
            visit(root, &path, cancelled, files, read);
        } else if let Ok(relative) = path.strip_prefix(root) {
            files.push(relative.to_string_lossy().into_owned());
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum MenuAction {
    Pass,
    Consumed,
    Bell,
    Dispatch(String),
    Picker(String),
}

#[derive(Default)]
pub struct FileMenu {
    pub open: bool,
    all: Vec<String>,
    matches: Vec<usize>,
    selected: usize,
    start: usize,
    query: String,
    dismissed: Option<String>,
}

impl FileMenu {
    pub fn install(&mut self, paths: Vec<String>, text: &str) {
        self.all = paths;
        self.update(text);
    }

    pub fn update(&mut self, text: &str) {
        if self.dismissed.as_deref() == Some(text) {
            return;
        }
        self.dismissed = None;
        self.open = false;
        self.matches.clear();
        let Some(start) = text.rfind('@') else {
            self.selected = 0;
            return;
        };
        let query = &text[start + 1..];
        if query.contains([' ', '\t', '\n']) {
            self.selected = 0;
            return;
        }
        self.open = true;
        self.start = start;
        self.query = fold(query);
        let mut secondary = Vec::new();
        for (index, path) in self.all.iter().enumerate() {
            let base = basename(path);
            if self.query.is_empty() || fold(base).starts_with(&self.query) {
                self.matches.push(index);
                if self.matches.len() == MATCH_LIMIT {
                    break;
                }
            } else if secondary.len() < MATCH_LIMIT && fold(path).contains(&self.query) {
                secondary.push(index);
            }
        }
        self.matches
            .extend(secondary.into_iter().take(MATCH_LIMIT - self.matches.len()));
        if self.selected >= self.matches.len() {
            self.selected = 0;
        }
    }

    pub fn key(&mut self, editor: &mut Editor, key: KeyEvent) -> MenuAction {
        if !self.open {
            return MenuAction::Pass;
        }
        match menu_code(key) {
            Some(KeyCode::Esc) => {
                self.open = false;
                self.dismissed = Some(editor.text().to_owned());
            }
            Some(KeyCode::Up) => self.selected = self.selected.saturating_sub(1),
            Some(KeyCode::Down) => {
                self.selected = (self.selected + 1).min(self.matches.len().saturating_sub(1))
            }
            Some(code @ (KeyCode::Tab | KeyCode::Enter)) => {
                let Some(index) = self.matches.get(self.selected) else {
                    return if code == KeyCode::Tab {
                        MenuAction::Consumed
                    } else {
                        MenuAction::Pass
                    };
                };
                let path = &self.all[*index];
                let reference = if path.chars().any(char::is_whitespace) {
                    let prefix = &editor.text()[..self.start];
                    let separator = if !prefix.is_empty() && !prefix.ends_with(char::is_whitespace)
                    {
                        " "
                    } else {
                        ""
                    };
                    let quoted = serde_json::to_string(path).expect("strings serialize to JSON");
                    format!("{separator}@{quoted} ")
                } else {
                    format!("@{path} ")
                };
                editor.replace(self.start..editor.text().len(), &reference);
                self.update(editor.text());
            }
            _ => return MenuAction::Pass,
        }
        MenuAction::Consumed
    }

    pub fn lines(&self, height: u16) -> Vec<Line<'static>> {
        self.themed_lines(height, Palette::for_theme(ThemeKind::Dark))
    }

    pub(crate) fn themed_lines(&self, height: u16, palette: Palette) -> Vec<Line<'static>> {
        if !self.open {
            return Vec::new();
        }
        menu_lines(
            self.matches.len(),
            self.selected,
            height,
            palette,
            |index| {
                let path = &self.all[self.matches[index]];
                let mut spans = vec![Span::raw(if index == self.selected {
                    "› "
                } else {
                    "  "
                })];
                if let Some(range) = match_range(path, &self.query) {
                    spans.extend([
                        Span::raw(path[..range.start].to_owned()),
                        Span::styled(
                            path[range.clone()].to_owned(),
                            palette.accent.add_modifier(Modifier::BOLD),
                        ),
                        Span::raw(path[range.end..].to_owned()),
                    ]);
                } else {
                    spans.push(Span::raw(path.clone()));
                }
                Line::from(spans)
            },
            "↑/↓ select · Tab/Enter complete · Esc close",
        )
    }
}

fn fold(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

fn basename(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|part| part.to_str())
        .unwrap_or(path)
}

fn match_range(path: &str, query: &str) -> Option<Range<usize>> {
    if query.is_empty() {
        return None;
    }
    let (lowered, indices) = path.char_indices().fold(
        (String::new(), Vec::new()),
        |(mut text, mut indices), (offset, value)| {
            let start = text.len();
            text.extend(value.to_lowercase());
            indices.extend((start..text.len()).map(|_| offset..offset + value.len_utf8()));
            (text, indices)
        },
    );
    let base = basename(path);
    let from = if path.ends_with(base) && fold(base).starts_with(query) {
        fold(&path[..path.len() - base.len()]).len()
    } else {
        lowered.find(query)?
    };
    Some(indices[from].start..indices[from + query.len() - 1].end)
}

#[derive(Clone, Default)]
pub struct MenuCommand {
    /// Canonical command including its leading slash.
    pub name: String,
    pub aliases: Vec<String>,
    pub picker: Option<String>,
}

impl MenuCommand {
    fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.name.as_str()).chain(self.aliases.iter().map(String::as_str))
    }
}

#[derive(Default)]
pub struct CommandMenu {
    pub open: bool,
    all: Vec<MenuCommand>,
    matches: Vec<usize>,
    selected: usize,
}

impl CommandMenu {
    pub fn new(commands: Vec<MenuCommand>) -> Self {
        Self {
            all: commands,
            ..Self::default()
        }
    }

    pub fn update(&mut self, text: &str) {
        let prefix = text.trim_end_matches('\n');
        self.open = prefix.starts_with('/') && !prefix.contains(char::is_whitespace);
        self.matches.clear();
        if self.open {
            self.matches
                .extend(self.all.iter().enumerate().filter_map(|(index, command)| {
                    command
                        .names()
                        .any(|name| name.starts_with(prefix))
                        .then_some(index)
                }));
        }
        if self.selected >= self.matches.len() {
            self.selected = 0;
        }
    }

    pub fn key(&mut self, editor: &mut Editor, key: KeyEvent) -> MenuAction {
        if !self.open {
            return MenuAction::Pass;
        }
        match menu_code(key) {
            Some(KeyCode::Esc) => {
                editor.set(String::new());
                self.update(editor.text());
            }
            Some(KeyCode::Up) => self.selected = self.selected.saturating_sub(1),
            Some(KeyCode::Down) => {
                self.selected = (self.selected + 1).min(self.matches.len().saturating_sub(1))
            }
            Some(KeyCode::Tab) => return self.complete(editor),
            Some(KeyCode::Enter) => {
                let input = editor.text().trim_end_matches('\n');
                let Some(index) = self
                    .matches
                    .iter()
                    .copied()
                    .find(|&idx| self.all[idx].names().any(|name| name == input))
                    .or_else(|| self.matches.get(self.selected).copied())
                else {
                    return MenuAction::Pass;
                };
                let name = self.all[index].name.clone();
                editor.set(String::new());
                self.update(editor.text());
                return MenuAction::Dispatch(name);
            }
            _ => return MenuAction::Pass,
        }
        MenuAction::Consumed
    }

    fn complete(&mut self, editor: &mut Editor) -> MenuAction {
        let Some(&selected) = self.matches.get(self.selected) else {
            return MenuAction::Bell;
        };
        let input = editor.text().trim_end_matches('\n');
        let exact = self
            .matches
            .iter()
            .copied()
            .find(|&index| self.all[index].name == input)
            .or_else(|| {
                self.matches
                    .iter()
                    .copied()
                    .find(|&index| self.all[index].aliases.iter().any(|alias| alias == input))
            });
        if exact.is_none() && self.matches.len() > 1 {
            let prefix = self
                .matches
                .iter()
                .map(|&index| self.all[index].name.as_str())
                .reduce(common_prefix)
                .unwrap_or("");
            if prefix.starts_with(input) && prefix.len() > input.len() {
                editor.set(prefix.to_owned());
                self.update(editor.text());
                return MenuAction::Consumed;
            }
        }
        let command = &self.all[exact.unwrap_or(selected)];
        editor.set(format!("{} ", command.name));
        let action = command
            .picker
            .clone()
            .map_or(MenuAction::Consumed, MenuAction::Picker);
        self.update(editor.text());
        action
    }

    pub fn lines(&self, height: u16) -> Vec<Line<'static>> {
        self.themed_lines(height, Palette::for_theme(ThemeKind::Dark))
    }

    pub(crate) fn themed_lines(&self, height: u16, palette: Palette) -> Vec<Line<'static>> {
        if !self.open {
            return Vec::new();
        }
        menu_lines(
            self.matches.len(),
            self.selected,
            height,
            palette,
            |index| {
                let arrow = if index == self.selected { "› " } else { "  " };
                Line::from(format!("{arrow}{}", self.all[self.matches[index]].name))
            },
            "↑/↓ select · Tab complete · Enter run",
        )
    }
}

fn common_prefix<'a>(left: &'a str, right: &str) -> &'a str {
    let bytes = left
        .chars()
        .zip(right.chars())
        .take_while(|(a, b)| a == b)
        .map(|(character, _)| character.len_utf8())
        .sum();
    &left[..bytes]
}

fn menu_code(event: KeyEvent) -> Option<KeyCode> {
    (event.kind != KeyEventKind::Release && event.modifiers == KeyModifiers::NONE)
        .then_some(event.code)
}

fn menu_lines(
    len: usize,
    selected: usize,
    height: u16,
    palette: Palette,
    render: impl Fn(usize) -> Line<'static>,
    hint: &'static str,
) -> Vec<Line<'static>> {
    match (height, len) {
        (0, _) => Vec::new(),
        (_, 0) => vec![Line::styled("  (no matches)", palette.muted)],
        _ => {
            let rows = usize::from(height.saturating_sub(1)).clamp(1, WINDOW);
            let start = (selected + 1).saturating_sub(rows);
            let mut lines: Vec<_> = (start..len)
                .take(rows)
                .map(|index| {
                    let style = if index == selected {
                        palette.accent.add_modifier(Modifier::BOLD)
                    } else {
                        palette.muted
                    };
                    render(index).style(style)
                })
                .collect();
            if lines.len() < usize::from(height) {
                lines.push(Line::styled(hint, palette.muted));
            }
            lines
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_scan_takes_the_first_five_thousand_sorted_paths() {
        let root = Path::new("root");
        let cancelled = AtomicBool::new(false);
        let files = scan_with(root, &cancelled, &|dir| {
            assert_eq!(
                dir, root,
                "the directory after the cap must never be opened"
            );
            Some((0..5_010).rev().map(|index| {
                let name = if index == 5_009 {
                    "z-directory".into()
                } else {
                    format!("file-{index:04}.txt").into()
                };
                Some((name, move || Some(index == 5_009)))
            }))
        });
        let expected: Vec<_> = (0..5_000)
            .map(|index| format!("file-{index:04}.txt"))
            .collect();
        assert_eq!(files, expected);
    }

    #[test]
    fn cancellation_stops_consuming_an_all_ignored_directory() {
        let root = Path::new("root");
        let cancelled = AtomicBool::new(false);
        let files = scan_with(root, &cancelled, &|dir| {
            assert_eq!(dir, root);
            let cancelled = &cancelled;
            Some((0..10_000).map(move |index| {
                assert!(index < 3, "enumeration continued after cancellation");
                if index == 2 {
                    cancelled.store(true, Ordering::Relaxed);
                }
                Some((format!(".ignored-{index}").into(), || {
                    panic!("ignored entries must not be inspected")
                }))
            }))
        });
        assert!(cancelled.load(Ordering::Relaxed));
        assert!(files.is_empty());
    }
}

#[test]
fn selected_paths_with_spaces_reach_attachment_detectors() {
    use arbitrate_core::{filerefs, imgrefs};

    let mut editor = Editor::default();
    let mut menu = FileMenu::default();
    editor.set("attach @".to_owned());
    menu.install(vec!["样例 photo.png".into()], editor.text());
    assert_eq!(
        menu.key(
            &mut editor,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
        ),
        MenuAction::Consumed
    );
    assert_eq!(
        imgrefs::detect_with(editor.text(), |path| {
            matches!(path, "样例 photo.png" | "photo.png")
        }),
        ["样例 photo.png"]
    );
    assert!(imgrefs::detect_with(editor.text(), |path| path == "photo.png").is_empty());

    editor.set("read @".to_owned());
    menu.install(vec!["team report.pdf".into()], editor.text());
    assert_eq!(
        menu.key(&mut editor, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
        MenuAction::Consumed
    );
    assert_eq!(
        filerefs::detect_refs_with(editor.text(), |path| {
            matches!(path, "team report.pdf" | "report.pdf")
        }),
        [filerefs::Ref {
            path: "team report.pdf".into(),
            rich: false,
        }]
    );
    assert!(filerefs::detect_refs_with(editor.text(), |path| path == "report.pdf").is_empty());
}
