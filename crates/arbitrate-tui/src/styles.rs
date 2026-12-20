use ratatui::style::{Color, Modifier, Style};

use crate::markdown::ThemeKind;

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub user: Style,
    pub text: Style,
    pub muted: Style,
    pub reasoning: Style,
    pub tool: Style,
    pub error: Style,
    pub accent: Style,
    pub success: Style,
}

impl Palette {
    pub fn for_theme(theme: ThemeKind) -> Self {
        let [user, text, muted, reasoning, tool, error, accent, success] = match theme {
            ThemeKind::Dark => [117, 250, 241, 242, 180, 203, 177, 114],
            ThemeKind::Light => [33, 235, 245, 243, 136, 196, 134, 70],
        }
        .map(|index| Style::default().fg(Color::Indexed(index)));
        Self {
            user,
            text,
            muted,
            reasoning: reasoning.add_modifier(Modifier::ITALIC),
            tool,
            error,
            accent,
            success,
        }
    }
}

pub fn resolve_theme(
    cli: Option<&str>,
    env: Option<&str>,
    stdin_tty: bool,
    stdout_tty: bool,
    probe: impl FnOnce() -> Option<ThemeKind>,
) -> ThemeKind {
    let choice = cli
        .filter(|value| matches!(*value, "dark" | "light"))
        .or_else(|| env.filter(|value| !value.is_empty()));
    match choice {
        Some("light") => ThemeKind::Light,
        Some(_) => ThemeKind::Dark,
        _ if stdin_tty && stdout_tty => probe().unwrap_or(ThemeKind::Dark),
        _ => ThemeKind::Dark,
    }
}
