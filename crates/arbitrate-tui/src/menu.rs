//! Inline argument completion, modal choices, and scrollable help.

use arbitrate_core::keymap::KeyMap;
use arbitrate_llm::opencatalog::Catalogue;
use crossterm::event::KeyCode;
use ratatui::text::Line;

use crate::{
    commands,
    render::{plain_lines, sanitize, truncate_line},
    styles::Palette,
};

const WINDOW: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub description: String,
}

pub fn choices(purpose: &str, skills: &[Choice]) -> Vec<Choice> {
    if purpose == "skill-name" {
        return skills.to_vec();
    }
    let rows: &[(&str, &str)] = match purpose {
        "help-topic" => &[
            ("all", "Show all help"),
            ("commands", "List slash commands"),
            ("keys", "Show active key bindings"),
            ("about", "Show version, license, and project link"),
        ],
        "effort" => &[
            ("off", "Use the model's default thinking behavior"),
            ("high", "Enable Thinking with high effort"),
            ("max", "Enable Thinking with maximum effort"),
        ],
        "setup-provider" => &[
            ("deepseek", "DeepSeek"),
            ("anthropic", "Anthropic"),
            ("openai", "OpenAI"),
            ("gemini", "Gemini"),
        ],
        _ => commands::ALL
            .iter()
            .find(|command| command.picker == Some(purpose))
            .map_or(&[], |command| command.verbs),
    };
    choice_rows(rows)
}

pub fn models(provider: &str) -> Vec<Choice> {
    let rows: &[(&str, &str)] = match provider.to_ascii_lowercase().as_str() {
        "" | "deepseek" => &[(
            "deepseek-flash",
            "DeepSeek V4.1 Flash · chat, tools, and vision",
        )],
        "anthropic" => &[
            ("claude-sonnet-4-20250514", "Claude Sonnet 4"),
            ("claude-3-5-sonnet-20241022", "Claude 3.5 Sonnet"),
        ],
        "openai" => &[("gpt-4o", "GPT-4o"), ("gpt-4o-mini", "GPT-4o mini")],
        "gemini" => &[
            ("gemini-2.0-flash", "Gemini 2.0 Flash"),
            ("gemini-1.5-pro", "Gemini 1.5 Pro"),
        ],
        "opencode" => {
            return Catalogue::new()
                .rows()
                .into_iter()
                .map(|row| Choice {
                    id: row.id,
                    description: row.label,
                })
                .collect();
        }
        _ => &[],
    };
    choice_rows(rows)
}

fn choice_rows(rows: &[(&str, &str)]) -> Vec<Choice> {
    rows.iter()
        .map(|&(id, description)| Choice {
            id: id.into(),
            description: description.into(),
        })
        .collect()
}

pub fn picker_request(input: &str) -> Option<(&'static str, &str)> {
    let (name, tail) = input.trim_end_matches('\n').split_once(' ')?;
    let tag = commands::lookup(name)?.picker?;
    let (tag, filter) = match (tag, tail.strip_prefix("use ")) {
        ("skill-verb", Some(skill)) => ("skill-name", skill),
        _ => (tag, tail),
    };
    (!filter.contains(char::is_whitespace)).then_some((tag, filter))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Pick {
    /// The selected ID, interpreted by the caller according to the picker purpose.
    Run(String),
    /// The draft to put back into the chat editor.
    Fill(String),
}

pub struct Picker {
    purpose: String,
    choices: Vec<Choice>,
    matches: Vec<usize>,
    selected: usize,
    filter: Option<String>,
    current: Option<usize>,
}

impl Picker {
    pub fn new(purpose: &str, choices: Vec<Choice>, current: &str) -> Self {
        let current = choices.iter().position(|choice| {
            choice.id == current
                || (purpose == "setup-provider" && choice.id.eq_ignore_ascii_case(current))
        });
        Self {
            purpose: purpose.into(),
            matches: (0..choices.len()).collect(),
            choices,
            selected: current.unwrap_or(0),
            filter: None,
            current,
        }
    }

    pub fn inline(purpose: &str, choices: Vec<Choice>, current: &str, input: &str) -> Option<Self> {
        let mut picker = Self::new(purpose, choices, current);
        picker.filter = Some(String::new());
        picker.update(input).then_some(picker)
    }

    pub fn purpose(&self) -> &str {
        &self.purpose
    }

    pub fn is_inline(&self) -> bool {
        self.filter.is_some()
    }

    /// Refresh inline completion from the draft and report whether it should stay open.
    pub fn update(&mut self, input: &str) -> bool {
        let Some(previous) = &mut self.filter else {
            return !self.matches.is_empty();
        };
        let Some((_, filter)) = picker_request(input).filter(|(tag, _)| *tag == self.purpose)
        else {
            return false;
        };
        let filter = filter.to_lowercase();
        if *previous != filter {
            self.matches.clear();
            self.matches.extend(
                self.choices
                    .iter()
                    .enumerate()
                    .filter(|(_, choice)| choice.id.to_lowercase().starts_with(&filter))
                    .map(|(index, _)| index),
            );
            self.selected = if filter.is_empty() {
                self.current.unwrap_or(0)
            } else {
                self.matches
                    .iter()
                    .position(|&index| self.choices[index].id.eq_ignore_ascii_case(&filter))
                    .unwrap_or(0)
            };
            *previous = filter;
        }
        !self.matches.is_empty()
    }

    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn move_down(&mut self) {
        self.selected = (self.selected + 1).min(self.matches.len().saturating_sub(1));
    }

    pub fn accept(&self) -> Option<Pick> {
        let id = &self.choices[*self.matches.get(self.selected)?].id;
        let prefix = match self.purpose.as_str() {
            "skill-verb" => Some("/skill"),
            "skill-name" => Some("/skill use"),
            tag => tag.strip_prefix("subcmd:"),
        };
        Some(match prefix {
            Some(prefix) => Pick::Fill(format!("{prefix} {id} ")),
            None => Pick::Run(id.clone()),
        })
    }

    pub fn lines(&self, height: u16) -> Vec<String> {
        let rows = usize::from(height).min(WINDOW);
        let start = (self.selected + 1).saturating_sub(rows);
        self.matches
            .iter()
            .enumerate()
            .skip(start)
            .take(rows)
            .map(|(index, &choice)| {
                let Choice { id, description } = &self.choices[choice];
                let arrow = if index == self.selected { '›' } else { ' ' };
                let row = if description.is_empty() {
                    format!("{arrow} {id}")
                } else {
                    format!("{arrow} {id} · {description}")
                };
                sanitize(&row).replace('\n', " ")
            })
            .collect()
    }

    pub fn lines_with_width(
        &self,
        width: u16,
        height: u16,
        palette: Palette,
    ) -> Vec<Line<'static>> {
        if width == 0 || height == 0 {
            return vec![];
        }
        let rows = usize::from(height).min(WINDOW);
        let start = (self.selected + 1).saturating_sub(rows);
        self.matches
            .iter()
            .enumerate()
            .skip(start)
            .take(rows)
            .map(|(index, &choice)| {
                let Choice { id, description } = &self.choices[choice];
                let arrow = if index == self.selected { '›' } else { ' ' };
                let row = if description.is_empty() {
                    format!("{arrow} {id}")
                } else {
                    format!("{arrow} {id} · {description}")
                };
                let style = if index == self.selected {
                    palette.accent
                } else {
                    palette.text
                };
                truncate_line(&sanitize(&row).replace('\n', " "), width, style)
            })
            .collect()
    }
}

pub struct Help {
    content: Vec<String>,
    offset: usize,
}

impl Help {
    pub fn new(topic: &str, keys: &KeyMap, version: &str) -> Self {
        let mut content = Vec::new();
        match topic {
            "commands" => command_help(&mut content),
            "keys" => key_help(&mut content, keys),
            "about" => about_help(&mut content, version),
            _ => {
                content.extend(["arbitrate help".into(), String::new()]);
                command_help(&mut content);
                content.push(String::new());
                key_help(&mut content, keys);
                if topic == "all" {
                    content.push(String::new());
                    about_help(&mut content, version);
                }
            }
        }
        Self { content, offset: 0 }
    }

    /// Returns false for keys that should dismiss help.
    pub fn scroll(&mut self, key: KeyCode, height: u16) -> bool {
        self.scroll_rows(key, self.content.len(), height)
    }

    pub fn scroll_with_width(&mut self, key: KeyCode, width: u16, height: u16) -> bool {
        let total = self
            .wrapped(width, Palette::for_theme(crate::markdown::ThemeKind::Dark))
            .len();
        self.scroll_rows(key, total, height)
    }

    fn scroll_rows(&mut self, key: KeyCode, total: usize, height: u16) -> bool {
        let page = usize::from(height);
        let limit = total.saturating_sub(page);
        let offset = self.offset.min(limit);
        self.offset = match key {
            KeyCode::Up | KeyCode::Char('k') => offset.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => (offset + 1).min(limit),
            KeyCode::PageUp => offset.saturating_sub(page),
            KeyCode::PageDown => (offset + page).min(limit),
            KeyCode::Home => 0,
            KeyCode::End => limit,
            _ => return false,
        };
        true
    }

    pub fn lines(&self, height: u16) -> Vec<String> {
        let height = usize::from(height);
        let start = self.offset.min(self.content.len().saturating_sub(height));
        self.content
            .iter()
            .skip(start)
            .take(height)
            .cloned()
            .collect()
    }

    fn wrapped(&self, width: u16, palette: Palette) -> Vec<Line<'static>> {
        if width == 0 {
            return vec![];
        }
        let mut out = Vec::with_capacity(self.content.len());
        for line in &self.content {
            if line.is_empty() {
                out.push(Line::default());
            } else {
                out.extend(plain_lines(line, width, palette.text));
            }
        }
        out
    }

    pub fn lines_with_width(
        &self,
        width: u16,
        height: u16,
        palette: Palette,
    ) -> Vec<Line<'static>> {
        if width == 0 || height == 0 {
            return vec![];
        }
        let wrapped = self.wrapped(width, palette);
        let height = usize::from(height);
        let start = self.offset.min(wrapped.len().saturating_sub(height));
        wrapped.into_iter().skip(start).take(height).collect()
    }
}

fn command_help(output: &mut Vec<String>) {
    output.push("Commands".into());
    let mut rows: Vec<_> = commands::ALL.iter().collect();
    rows.sort_unstable_by_key(|command| command.name);
    for command in rows {
        let mut usage = command.usage.to_owned();
        for alias in command.aliases {
            usage.push_str(", ");
            usage.push_str(alias);
        }
        output.push(format!("  {usage}"));
        output.push(format!("    {}", command.description));
    }
}

fn key_help(output: &mut Vec<String>, keys: &KeyMap) {
    output.extend([
        "Keys".into(),
        "  Ctrl+J       Insert a newline".into(),
        "  Shift+Enter  Insert a newline on terminals reporting modifiers".into(),
        "  Tab          Complete input or accept a choice".into(),
    ]);
    for binding in keys.snapshot() {
        let label = if binding.source == "user" {
            format!("{} *", binding.key)
        } else {
            binding.key
        };
        output.push(format!("  {label:<13}{}", binding.description));
    }
    output.extend([
        String::new(),
        "  * Custom binding in ~/.arbitrate/keybindings.toml".into(),
        "  See `arbitrate keys actions` for the configurable actions.".into(),
    ]);
}

fn about_help(output: &mut Vec<String>, version: &str) {
    output.extend([
        "About arbitrate".into(),
        "  Terminal AI coding agent".into(),
        format!("  Version {version}"),
        "  MIT license".into(),
        "  https://github.com/bluetoblack9/JueHArbitrate".into(),
    ]);
}
