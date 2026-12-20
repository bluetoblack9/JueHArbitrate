use arbitrate_tui::{input::Editor, keynorm};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn deletes_whole_graphemes_and_preserves_unicode_cursor_on_resize() {
    let mut editor = Editor::default();
    editor.set("中文👩🏽‍💻e\u{301}".into());
    editor.key(key(KeyCode::Left), 5);
    editor.key(key(KeyCode::Backspace), 9);
    assert_eq!(editor.text(), "中文e\u{301}");
    let (_, x, y) = editor.layout(9);
    assert_eq!((x, y), (6, 0));
}

#[test]
fn history_skips_nonblank_drafts_and_restores_blank_draft() {
    let mut editor = Editor::default();
    editor.remember("first".into());
    editor.remember("second".into());
    editor.set("unsent".into());
    assert!(!editor.history_up());
    editor.set(" ".into());
    assert!(editor.history_up());
    assert_eq!(editor.text(), "second");
    assert!(editor.history_up());
    assert_eq!(editor.text(), "first");
    assert!(editor.history_down());
    assert!(editor.history_down());
    assert_eq!(editor.text(), " ");
}

#[test]
fn ime_control_runes_and_backtab_use_canonical_keys() {
    assert_eq!(keynorm::normalize(key(KeyCode::Char('\r'))), "enter");
    assert_eq!(keynorm::normalize(key(KeyCode::Char('\x08'))), "backspace");
    assert_eq!(keynorm::normalize(key(KeyCode::BackTab)), "shift+tab");
    let released = KeyEvent::new_with_kind(
        KeyCode::Char('x'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    let mut editor = Editor::default();
    editor.key(released, 10);
    assert!(editor.text().is_empty());
}

use arbitrate_tui::filepicker::{CommandMenu, FileMenu, MenuAction, MenuCommand};

#[test]
fn path_menu_ranks_basename_and_consumes_one_enter() {
    let mut editor = Editor::default();
    editor.set("review @汉".into());
    let mut menu = FileMenu::default();
    menu.install(vec!["a/汉/c.md".into(), "z/汉.md".into()], editor.text());
    assert_eq!(
        menu.key(&mut editor, key(KeyCode::Enter)),
        MenuAction::Consumed
    );
    assert_eq!(editor.text(), "review @z/汉.md ");
    assert_eq!(menu.key(&mut editor, key(KeyCode::Enter)), MenuAction::Pass);
}

#[test]
fn command_exact_name_beats_an_earlier_longer_name() {
    let mut editor = Editor::default();
    editor.set("/skill".into());
    let mut menu = CommandMenu::new(vec![
        MenuCommand {
            name: "/skills".into(),
            ..Default::default()
        },
        MenuCommand {
            name: "/skill".into(),
            ..Default::default()
        },
    ]);
    menu.update(editor.text());
    assert_eq!(
        menu.key(&mut editor, key(KeyCode::Tab)),
        MenuAction::Consumed
    );
    assert_eq!(editor.text(), "/skill ");
}

#[test]
fn disabled_keylog_creates_no_file() {
    use arbitrate_tui::keylog::KeyLog;
    assert!(KeyLog::open(None, &[]).unwrap().is_none());
}

#[path = "fixtures/test_dir.rs"]
mod test_dir;

#[test]
fn scan_skips_hidden_and_ignored_names_and_stops_on_cancel() {
    use std::{fs, sync::atomic::AtomicBool};
    let dir = test_dir::TestDir::new();
    for name in ["b", "target", ".hidden"] {
        fs::create_dir(dir.0.join(name)).unwrap();
        fs::write(dir.0.join(name).join("file.txt"), "").unwrap();
    }
    fs::write(dir.0.join("a.txt"), "").unwrap();
    let files = arbitrate_tui::filepicker::scan(&dir.0, &AtomicBool::new(false));
    let nested = std::path::Path::new("b").join("file.txt");
    assert_eq!(
        files,
        vec![String::from("a.txt"), nested.to_string_lossy().into_owned()]
    );
    assert!(arbitrate_tui::filepicker::scan(&dir.0, &AtomicBool::new(true)).is_empty());
}

#[test]
fn keylog_appends_raw_keys_in_order_and_protects_data_root() {
    use arbitrate_tui::keylog::KeyLog;
    use std::fs;
    let dir = test_dir::TestDir::new();
    let protected = dir.0.join("protected");
    let blocked = protected.join("key.log");
    assert!(
        KeyLog::open(Some(&blocked), &[protected])
            .unwrap()
            .is_none()
    );
    let path = dir.0.join("key.log");
    {
        let log = KeyLog::open(Some(&path), &[]).unwrap().unwrap();
        log.record(key(KeyCode::Char('\n')));
        log.record(key(KeyCode::Enter));
    }
    let contents = fs::read_to_string(path).unwrap();
    assert!(contents.starts_with("--- keylog start "));
    assert!(
        contents
            .lines()
            .nth(1)
            .unwrap()
            .contains("code=0xa text=\"\\n\"")
    );
    assert!(contents.lines().nth(2).unwrap().contains("str=\"enter\""));
}

#[test]
fn editor_layout_clips_whole_graphemes_at_narrow_widths() {
    let mut editor = Editor::default();
    editor.set("中a".into());
    for width in 0..=3 {
        let (lines, x, y) = editor.layout(width);
        assert!(
            lines.iter().all(|line| line.width() <= usize::from(width)),
            "width {width}"
        );
        assert!(x < width.max(1));
        assert!(y < 3);
        assert_eq!(editor.text(), "中a");
    }
}

#[test]
fn path_menu_highlights_the_basename_match_when_it_ranks_first() {
    use ratatui::style::Modifier;

    let mut menu = FileMenu::default();
    let path = std::path::Path::new("汉-parent").join("汉.txt");
    menu.install(vec![path.to_string_lossy().into_owned()], "@汉");
    let lines = menu.lines(2);
    let spans = &lines[0].spans;
    assert_eq!(
        spans[1].content,
        format!("汉-parent{}", std::path::MAIN_SEPARATOR)
    );
    assert_eq!(spans[2].content, "汉");
    assert!(spans[2].style.add_modifier.contains(Modifier::BOLD));
}

#[cfg(unix)]
#[test]
fn no_save_keylog_does_not_resolve_an_unreachable_parent_into_a_protected_alias() {
    use arbitrate_tui::keylog::KeyLog;
    use std::{fs, os::unix::fs::symlink};
    let dir = test_dir::TestDir::new();
    let protected = dir.0.join("protected");
    fs::create_dir(&protected).unwrap();
    symlink(&protected, dir.0.join("alias")).unwrap();
    let requested = dir.0.join("missing/../alias/key.log");
    let log = KeyLog::open(Some(&requested), std::slice::from_ref(&protected));
    drop(log);
    assert!(!protected.join("key.log").exists());
}
