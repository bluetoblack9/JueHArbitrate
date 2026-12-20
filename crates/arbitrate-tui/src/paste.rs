//! Clipboard capture and the legacy conhost paste guard.

use std::time::Duration;

use arbitrate_tools::cancel::CancelSignal;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::clipimage::{GrabError, GrabOptions, grab, read_clipboard_text};
use crate::keynorm::canonical;
use crate::ports::Clipboard;

pub fn legacy_enabled(windows: bool, wt: &str, term: &str, conemu: &str, mode: &str) -> bool {
    match mode.to_ascii_lowercase().as_str() {
        "1" | "true" | "on" => true,
        "0" | "false" | "off" => false,
        _ => windows && wt.is_empty() && term.is_empty() && conemu.is_empty(),
    }
}

pub fn legacy_enter(key: KeyEvent, since_text: Option<Duration>) -> bool {
    key.kind != KeyEventKind::Release
        && canonical(key).code == KeyCode::Enter
        && since_text.is_some_and(|delay| delay < Duration::from_millis(50))
}

pub fn clipboard_key(key: KeyEvent) -> bool {
    key.kind != KeyEventKind::Release
        && matches!(key.code, KeyCode::Char('v' | 'V'))
        && (key.modifiers - KeyModifiers::SHIFT) == KeyModifiers::CONTROL
}

pub async fn capture(
    ctx: &CancelSignal,
    options: GrabOptions,
) -> Result<Option<Clipboard>, String> {
    match grab(ctx, options).await {
        Ok(path) => return Ok(Some(Clipboard::Image(path))),
        Err(GrabError::Cancelled) => return Ok(None),
        Err(_) => {}
    }
    match read_clipboard_text(ctx).await {
        Ok(text) if !text.is_empty() => Ok(Some(Clipboard::Text(text))),
        Ok(_) | Err(GrabError::Cancelled | GrabError::ErrNoGrabber | GrabError::ErrNoImage) => {
            Ok(None)
        }
        Err(error) => Err(error.to_string()),
    }
}
