use std::{fs, sync::Arc, time::Duration};

use arbitrate_core::keymap;
use arbitrate_tui::{
    elm::CoreMsg,
    filepicker::MenuCommand,
    model::{Mode, Model, Startup},
    msg::{Effect, Intent, Msg, Target},
    ports::Clipboard,
    test_driver::TestHarness,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[path = "fixtures/test_dir.rs"]
mod test_dir;

fn harness(start: Startup) -> TestHarness<Model> {
    TestHarness::new(80, 24, 1, Model::new(start))
}

fn event(code: KeyCode, modifiers: KeyModifiers) -> Msg {
    CoreMsg::Key(KeyEvent::new(code, modifiers)).into()
}

fn key(code: KeyCode) -> Msg {
    event(code, KeyModifiers::NONE)
}

fn paste(value: &str) -> Msg {
    CoreMsg::Paste(value.to_owned()).into()
}

#[test]
fn loaded_submit_binding_bypasses_legacy_guard_and_release_does_not_submit() {
    let temp = test_dir::TestDir::new();
    let config = temp.0.join("keybindings.toml");
    fs::write(&config, "[bindings]\nsubmit = 'f2'\nclear-screen = 'tab'\n").unwrap();
    let mut warnings = Vec::new();
    let (keys, applied) = keymap::load(&config, &mut warnings);
    assert!(applied);
    assert!(
        String::from_utf8(warnings)
            .unwrap()
            .contains("reserved key")
    );
    let mut model = harness(Startup {
        legacy: true,
        keys: Some(Arc::new(keys)),
        ..Default::default()
    });

    model.send(key(KeyCode::Char('中')));
    model.send(Msg::Time(Duration::from_millis(49), 0));
    let released =
        KeyEvent::new_with_kind(KeyCode::F(2), KeyModifiers::NONE, KeyEventKind::Release);
    assert!(model.send(CoreMsg::Key(released).into()).is_empty());
    assert!(model.send(key(KeyCode::Enter)).is_empty());
    let effects = model.send(key(KeyCode::F(2)));
    assert!(
        matches!(effects.as_slice(), [Effect::Prepare(_, submission)] if submission.text == "中")
    );
}

#[test]
fn legacy_enter_uses_strict_threshold_and_windows_terminal_can_submit_ime_text() {
    let mut legacy = harness(Startup {
        legacy: true,
        ..Default::default()
    });
    legacy.send(key(KeyCode::Char('a')));
    legacy.send(Msg::Time(Duration::from_millis(49), 0));
    assert!(legacy.send(key(KeyCode::Enter)).is_empty());
    assert_eq!(legacy.model().editor.text(), "a\n");
    legacy.send(Msg::Time(Duration::from_millis(50), 0));
    assert!(
        matches!(legacy.send(key(KeyCode::Enter)).as_slice(), [Effect::Prepare(_, submission)] if submission.text == "a")
    );

    let mut modern = harness(Startup::default());
    modern.send(key(KeyCode::Char('语')));
    assert!(
        matches!(modern.send(key(KeyCode::Char('\r'))).as_slice(), [Effect::Prepare(_, submission)] if submission.text == "语")
    );
}

#[test]
fn batch_preempts_single_and_secret_only_receives_its_own_input() {
    let mut model = harness(Startup {
        log_keys: true,
        ..Default::default()
    });
    model.send(paste("draft"));
    model.send(Msg::Panel(Target::Secret, Some(vec![])));
    model.send(Msg::Panel(Target::Single, Some(vec![])));
    model.send(Msg::Panel(Target::Batch, Some(vec![])));

    assert!(matches!(
        model.send(key(KeyCode::Enter)).as_slice(),
        [
            Effect::Log(_),
            Effect::Intent(Intent::Key(Target::Batch, _))
        ]
    ));
    assert!(model.send(paste("blocked")).is_empty());
    model.send(Msg::Panel(Target::Batch, None));
    model.send(Msg::Panel(Target::Single, None));
    assert!(matches!(
        model.send(key(KeyCode::Char('s'))).as_slice(),
        [Effect::Intent(Intent::Key(Target::Secret, _))]
    ));
    assert!(
        model
            .send(event(KeyCode::Char('v'), KeyModifiers::CONTROL))
            .is_empty()
    );
    assert!(matches!(
        model.send(paste("a\r\nb")).as_slice(),
        [Effect::Intent(Intent::Paste(Target::Secret, Clipboard::Text(value)))] if value == "a\nb"
    ));
    assert_eq!(model.model().editor.text(), "draft");
}

#[test]
fn stale_capture_is_discarded_after_reopening_the_same_editor() {
    let mut model = harness(Startup::default());
    model.send(paste("draft"));
    model.send(Msg::Panel(Target::Memory, Some(vec![])));
    let first = model.send(event(KeyCode::Char('v'), KeyModifiers::CONTROL));
    let [Effect::Capture(old)] = first.as_slice() else {
        panic!("expected one clipboard request, got {first:?}");
    };
    assert!(matches!(
        model.send(Msg::Panel(Target::Memory, None)).as_slice(),
        [Effect::CancelCapture]
    ));
    model.send(Msg::Panel(Target::Memory, Some(vec![])));
    let next = model.send(event(
        KeyCode::Char('V'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    let [Effect::Capture(current)] = next.as_slice() else {
        panic!("expected a new clipboard request, got {next:?}");
    };
    assert_ne!(old, current);
    assert!(
        model
            .send(Msg::Captured(*old, Some(Clipboard::Text("stale".into()))))
            .is_empty()
    );
    assert!(matches!(
        model.send(Msg::Captured(*current, Some(Clipboard::Text("current".into())))).as_slice(),
        [Effect::Intent(Intent::Paste(Target::Memory, Clipboard::Text(text)))] if text == "current"
    ));
    assert_eq!(model.model().editor.text(), "draft");
}

#[test]
fn stale_scan_is_discarded_and_accepting_a_current_path_does_not_submit() {
    let mut model = harness(Startup {
        cwd: "original".into(),
        ..Default::default()
    });
    let old = model.send(Msg::Start);
    let [Effect::Scan(old, _)] = old.as_slice() else {
        panic!("expected scan: {old:?}");
    };
    let current = model.send(Msg::Switch(Box::new(Startup {
        cwd: "current".into(),
        ..Default::default()
    })));
    let [Effect::Scan(current, _)] = current.as_slice() else {
        panic!("expected scan: {current:?}");
    };
    model.send(paste("@汉"));
    model.send(Msg::Scanned(*current, vec!["汉字.md".into()]));
    model.send(Msg::Scanned(*old, vec!["汉旧.md".into()]));
    assert!(model.send(key(KeyCode::Enter)).is_empty());
    assert_eq!(model.model().editor.text(), "@汉字.md ");
    assert!(
        matches!(model.send(key(KeyCode::Enter)).as_slice(), [Effect::Prepare(_, submission)] if submission.text == "@汉字.md")
    );
}

#[test]
fn command_menu_reopens_after_parameters_are_removed_and_dispatches_during_stream() {
    let mut model = harness(Startup {
        commands: vec![
            MenuCommand {
                name: "/skill".into(),
                ..Default::default()
            },
            MenuCommand {
                name: "/skills".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    });
    model.send(paste("start"));
    let effects = model.send(key(KeyCode::Enter));
    let [Effect::Prepare(id, _)] = effects.as_slice() else {
        panic!("expected prepare: {effects:?}");
    };
    model.send(Msg::Prepared(*id, Ok(Default::default())));
    model.send(Msg::Started(*id, Ok("start".into())));
    assert!(model.model().busy());

    model.send(paste("/skill "));
    model.send(key(KeyCode::Backspace));
    assert!(matches!(
        model.send(key(KeyCode::Enter)).as_slice(),
        [Effect::Intent(Intent::Command(value))] if value == "/skill"
    ));
    assert!(model.model().editor.text().is_empty());
    assert!(model.model().busy());
}

#[test]
fn mode_changes_are_visible_only_after_acknowledgement() {
    let mut model = harness(Startup::default());
    for (before, after) in [
        (Mode::Ask, Mode::Analyze),
        (Mode::Analyze, Mode::Yolo),
        (Mode::Yolo, Mode::Ask),
    ] {
        assert!(matches!(
            model.send(key(KeyCode::BackTab)).as_slice(),
            [Effect::ChangeMode(mode)] if *mode == after
        ));
        assert_eq!(model.model().start.status.mode, before);
        model.send(Msg::ModeChanged(after, Ok(())));
        assert_eq!(model.model().start.status.mode, after);
    }
}

#[test]
fn clipboard_and_bracketed_pastes_keep_request_order() {
    let mut h = harness(Startup::default());
    let effects = h.send(paste(""));
    let [Effect::Capture(id)] = effects.as_slice() else {
        panic!()
    };
    h.send(paste(" second"));
    h.send(paste(""));
    let next = h.send(Msg::Captured(*id, Some(Clipboard::Text("first".into()))));
    assert_eq!(h.model().editor.text(), "first second");
    let [Effect::Capture(next_id)] = next.as_slice() else {
        panic!()
    };
    h.send(Msg::Captured(
        *next_id,
        Some(Clipboard::Text(" third".into())),
    ));
    assert_eq!(h.model().editor.text(), "first second third");
}

fn started() -> TestHarness<Model> {
    let mut h = harness(Startup::default());
    h.send(paste("first"));
    let effects = h.send(key(KeyCode::Enter));
    let [Effect::Prepare(id, _)] = effects.as_slice() else {
        panic!()
    };
    h.send(Msg::Prepared(*id, Ok(Default::default())));
    h.send(Msg::Started(*id, Ok("first".into())));
    h
}

#[test]
fn steer_beats_queue_and_esc_revokes_preapproval_and_restores_the_queue() {
    for stop in [false, true] {
        let mut h = started();
        h.send(paste("queued"));
        h.send(key(KeyCode::Enter));
        h.send(paste("steer"));
        let fx = h.send(event(KeyCode::Enter, KeyModifiers::ALT));
        assert!(matches!(fx.as_slice(), [Effect::Cancel]));
        if stop {
            assert!(matches!(
                h.send(key(KeyCode::Esc)).as_slice(),
                [Effect::Revoke, Effect::Cancel]
            ));
            assert_eq!(h.model().editor.text(), "queued");
        }
        let fx = h.send(Msg::Idle(2));
        let submitted = fx.iter().find_map(|e| match e {
            Effect::Prepare(_, s) => Some(s.text.as_str()),
            _ => None,
        });
        assert_eq!(submitted, if stop { None } else { Some("steer") });
    }
}
#[test]
fn esc_does_not_restore_into_secret_or_branch_input() {
    for target in [Target::Secret, Target::Branch] {
        let mut h = started();
        h.send(key(KeyCode::Esc));
        h.send(Msg::Panel(target, Some(vec![])));
        h.send(Msg::Idle(1));
        assert_eq!(h.model().editor.text(), "");
    }
}
#[test]
fn keymap_reload_reads_arbitrate_root_and_buffers_warnings() {
    use arbitrate_core::paths::Paths;
    let dir = test_dir::TestDir::new();
    let paths = Paths::from_root(&dir.0);
    fs::write(
        paths.user_keybindings(),
        "[bindings]\nsubmit = 'f2'\nclear-screen = 'tab'\n",
    )
    .unwrap();
    let (msg, warning) = arbitrate_tui::run::load_keys(&paths);
    assert!(warning.contains("reserved"));
    let mut h = harness(Startup::default());
    h.send(msg);
    h.send(paste("new"));
    assert!(matches!(
        h.send(key(KeyCode::F(2))).as_slice(),
        [Effect::Prepare(..)]
    ));
}
#[test]
fn switch_during_active_turn_cannot_be_lost_to_esc_or_late_input() {
    let mut h = started();
    h.send(Msg::Switch(Box::new(Startup {
        session_id: "next".into(),
        ..Default::default()
    })));
    h.send(key(KeyCode::Esc));
    h.send(Msg::Idle(1));
    assert_eq!(h.model().start.session_id, "next");
}

#[test]
fn enter_while_draining_an_interrupt_keeps_the_new_draft() {
    let mut h = started();
    h.send(key(KeyCode::Esc));
    h.send(paste("during drain"));
    h.send(key(KeyCode::Enter));
    let fx = h.send(Msg::Idle(1));
    assert!(!fx.iter().any(|item| matches!(item, Effect::Prepare(..))));
    assert_eq!(h.model().editor.text(), "during drain");
    assert!(
        matches!(h.send(key(KeyCode::Enter)).as_slice(), [Effect::Prepare(_, s)] if s.text=="during drain")
    );
}

#[test]
fn restoring_the_interrupted_prompt_invalidates_a_late_clipboard_read() {
    let mut h = started();
    h.send(key(KeyCode::Esc));
    let fx = h.send(paste(""));
    let [Effect::Capture(id)] = fx.as_slice() else {
        panic!()
    };
    h.send(Msg::Idle(1));
    h.send(Msg::Captured(*id, Some(Clipboard::Text("late".into()))));
    assert_eq!(h.model().editor.text(), "first");
}

#[test]
fn dispatched_history_round_trips_a_path_with_spaces() {
    let mut h = harness(Startup::default());
    let fx = h.send(paste(""));
    let [Effect::Capture(id)] = fx.as_slice() else {
        panic!()
    };
    h.send(Msg::Captured(
        *id,
        Some(Clipboard::Image("dir/a b.png".into())),
    ));
    let fx = h.send(key(KeyCode::Enter));
    let [Effect::Prepare(id, first)] = fx.as_slice() else {
        panic!()
    };
    assert_eq!(first.images.len(), 1);
    h.send(Msg::Prepared(*id, Ok(Default::default())));
    h.send(Msg::Started(*id, Ok("image".into())));
    h.send(Msg::Idle(1));
    h.send(key(KeyCode::Up));
    let fx = h.send(key(KeyCode::Enter));
    assert!(
        matches!(fx.as_slice(), [Effect::Prepare(_, s)] if s.text == first.text && s.images == first.images)
    );
}

#[test]
fn argument_separator_opens_picker_and_backspace_restores_command_menu() {
    for tab in [true, false] {
        let mut h = harness(Startup {
            commands: vec![MenuCommand {
                name: "/model".into(),
                picker: Some("models".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        h.send(paste("/model"));
        let fx = h.send(key(if tab {
            KeyCode::Tab
        } else {
            KeyCode::Char(' ')
        }));
        assert!(matches!(fx.as_slice(), [Effect::Intent(Intent::Picker(tag))] if tag=="models"));
        h.send(Msg::Panel(Target::Picker, Some(vec!["choose".into()])));
        h.send(key(KeyCode::Backspace));
        assert_eq!(h.model().target(), Target::Chat);
        assert_eq!(h.model().editor.text(), "/model");
        h.render();
        assert!(h.render_to_string().contains("› /model"));
    }
}

#[test]
fn short_view_keeps_approval_visible_above_the_editor_and_status() {
    let mut h = started();
    h.send(paste("queued"));
    h.send(key(KeyCode::Enter));
    h.send(Msg::Panel(Target::Approval, Some(vec!["approve?".into()])));
    h.resize(40, 3);
    h.render();
    assert!(h.render_to_string().contains("approve?"));
}
