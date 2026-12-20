//! Convert terminal key events into core keymap names.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub fn canonical(mut event: KeyEvent) -> KeyEvent {
    event.code = match event.code {
        KeyCode::Char('\r' | '\n') if event.modifiers.is_empty() => KeyCode::Enter,
        KeyCode::Char('\x08') if event.modifiers.is_empty() => KeyCode::Backspace,
        KeyCode::BackTab => {
            event.modifiers.insert(KeyModifiers::SHIFT);
            KeyCode::Tab
        }
        other => other,
    };
    event
}

pub fn normalize(event: KeyEvent) -> String {
    raw_name(canonical(event))
}

pub(crate) fn raw_name(event: KeyEvent) -> String {
    let mut name = String::new();
    for (modifier, prefix) in [
        (KeyModifiers::CONTROL, "ctrl+"),
        (KeyModifiers::ALT, "alt+"),
        (KeyModifiers::SHIFT, "shift+"),
        (KeyModifiers::SUPER, "super+"),
        (KeyModifiers::HYPER, "hyper+"),
        (KeyModifiers::META, "meta+"),
    ] {
        if event.modifiers.contains(modifier)
            && !(modifier == KeyModifiers::SHIFT
                && matches!(event.code, KeyCode::Char(_))
                && event.modifiers == KeyModifiers::SHIFT)
        {
            name.push_str(prefix);
        }
    }
    match event.code {
        KeyCode::Char(' ') => name.push_str("space"),
        KeyCode::Char(value) => name.push(value),
        KeyCode::PageUp => name.push_str("pgup"),
        KeyCode::PageDown => name.push_str("pgdn"),
        KeyCode::F(value) => name.push_str(&format!("f{value}")),
        code => name.push_str(&format!("{code:?}").to_ascii_lowercase()),
    }
    name
}
