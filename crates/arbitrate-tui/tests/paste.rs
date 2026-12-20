use arbitrate_tui::{input::Editor, paste};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{path::PathBuf, time::Duration};

#[test]
fn paste_counts_lines_without_stripping_trailing_linefeeds() {
    let mut editor = Editor::default();
    editor.paste("a\r\nb\rc\n\n");
    assert_eq!(editor.text(), "a\nb\nc\n\n");
    editor.paste("d\r");
    assert!(editor.text().starts_with("📋 pasted 5 lines"));
    assert_eq!(editor.expanded().0, "a\nb\nc\n\nd\n");
}

#[test]
fn images_keep_structured_spans_after_refolding() {
    let mut editor = Editor::default();
    let path = PathBuf::from("some dir/image.png");
    editor.image(path.clone());
    editor.paste("\na\nb\nc");
    let (text, images) = editor.expanded();
    assert_eq!(text, "@some dir/image.png\na\nb\nc");
    assert_eq!(images, vec![(0..19, path)]);
}

#[test]
fn legacy_guard_respects_terminal_and_strict_time_boundary() {
    assert!(!paste::legacy_enabled(true, "wt", "", "", ""));
    assert!(paste::legacy_enabled(true, "wt", "", "", "ON"));
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert!(paste::legacy_enter(enter, Some(Duration::from_millis(49))));
    assert!(!paste::legacy_enter(enter, Some(Duration::from_millis(50))));
}

#[test]
fn manual_newline_does_not_fold_and_image_backspace_is_atomic() {
    let mut editor = Editor::default();
    editor.set("one\ntwo\nthree".into());
    editor.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT), 40);
    editor.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), 40);
    assert_eq!(editor.text(), "one\ntwo\nthree\nx");
    editor.image(PathBuf::from("file.png"));
    editor.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE), 40);
    assert_eq!(editor.text(), "one\ntwo\nthree\nx");
    assert!(editor.expanded().1.is_empty());
}

#[test]
fn marker_like_user_text_has_no_attachments() {
    let mut editor = Editor::default();
    editor.set("📋 image — press Enter to send".into());
    let (text, images) = editor.expanded();
    assert_eq!(text, editor.text());
    assert!(images.is_empty());
}

#[test]
fn empty_replacement_preserves_an_existing_image_span() {
    let mut editor = Editor::default();
    editor.image(PathBuf::from("file.png"));
    editor.replace(4..4, "");
    assert_eq!(editor.expanded().0, "@file.png");
}

#[test]
fn prompt_history_preserves_a_structured_image_path() {
    let mut editor = Editor::default();
    let path = PathBuf::from("some dir/image.png");
    let text = "@some dir/image.png and a follow-up".to_owned();
    let images = vec![(0..19, path)];
    editor.remember_with_images(text.clone(), images.clone());
    assert!(editor.history_up());
    assert_eq!(editor.expanded(), (text, images));
}

#[test]
fn legacy_guard_treats_unmodified_control_runes_as_enter() {
    let recent = Some(Duration::from_millis(49));
    for character in ['\r', '\n'] {
        let event = KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE);
        assert!(paste::legacy_enter(event, recent));
    }
    let rebound = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
    assert!(!paste::legacy_enter(rebound, recent));
}
