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
        let fx = h.send(Msg::Idle(h.model().streaming_turn().unwrap(), 2));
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
        h.send(Msg::Idle(h.model().streaming_turn().unwrap(), 1));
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
    h.send(Msg::Idle(h.model().streaming_turn().unwrap(), 1));
    assert_eq!(h.model().start.session_id, "next");
}

#[test]
fn enter_while_draining_an_interrupt_keeps_the_new_draft() {
    let mut h = started();
    h.send(key(KeyCode::Esc));
    h.send(paste("during drain"));
    h.send(key(KeyCode::Enter));
    let fx = h.send(Msg::Idle(h.model().streaming_turn().unwrap(), 1));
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
    h.send(Msg::Idle(h.model().streaming_turn().unwrap(), 1));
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
    h.send(Msg::Idle(h.model().streaming_turn().unwrap(), 1));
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

#[test]
fn unknown_slash_never_reaches_the_agent_and_plain_text_still_does() {
    let mut h = harness(Startup {
        commands: vec![MenuCommand {
            name: "/help".into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    h.send(paste("/helpp sensitive"));
    let result = h.send(key(KeyCode::Enter));
    assert!(matches!(&result[..], [Effect::Commit(_)]), "{result:?}");
    assert!(!h.model().busy());
    h.send(paste("explain /helpp"));
    assert!(
        matches!(&h.send(key(KeyCode::Enter))[..], [Effect::Prepare(_, s)] if s.text == "explain /helpp")
    );
}

fn product() -> TestHarness<Model> {
    harness(Startup {
        interactive: true,
        ..Default::default()
    })
}
fn submit(h: &mut TestHarness<Model>, line: &str) -> Vec<Effect> {
    h.send(paste(line));
    h.send(key(KeyCode::Enter))
}

#[test]
fn product_routes_exact_alias_before_highlight_and_guards_idle_commands() {
    let mut h = product();
    assert!(matches!(&submit(&mut h, "/q")[..], [Effect::Quit]));
    let mut h = product();
    assert!(matches!(
        &submit(&mut h, "/plan")[..],
        [Effect::ChangeMode(Mode::Analyze)]
    ));
    assert!(matches!(&submit(&mut h, "chat")[..], [Effect::Prepare(..)]));
    for cmd in [
        "/setup", "/clear", "/new", "/distill", "/compact", "/branch", "/upgrade",
    ] {
        let effects = submit(&mut h, cmd);
        assert!(
            matches!(&effects[..], [Effect::Commit(_)]),
            "{cmd}: {effects:?}"
        );
        assert_eq!(h.model().target(), Target::Chat);
    }
    assert!(submit(&mut h, "/keys").is_empty());
    assert_eq!(h.model().target(), Target::Help);
    h.send(key(KeyCode::Down));
    assert_eq!(h.model().target(), Target::Help);
    h.send(key(KeyCode::Char('a')));
    assert_eq!(h.model().target(), Target::Chat);
    assert_eq!(h.model().editor.text(), "");
}

#[test]
fn product_picker_backspace_reopens_primary_menu_and_setup_masks_secret() {
    let mut h = product();
    h.send(paste("/memory "));
    assert_eq!(h.model().target(), Target::Picker);
    h.send(key(KeyCode::Backspace));
    assert_eq!(h.model().target(), Target::Chat);
    assert_eq!(h.model().editor.text(), "/memory");
    h.send(key(KeyCode::Esc));
    h.send(paste("/setup"));
    h.send(key(KeyCode::Enter));
    assert_eq!(h.model().target(), Target::Picker);
    h.send(key(KeyCode::Enter));
    assert_eq!(h.model().target(), Target::Secret);
    h.send(paste("TEST_PRIVATE_KEY"));
    assert!(h.render());
    assert!(!format!("{:?}", h.screen_buffer()).contains("TEST_PRIVATE_KEY"));
    let fx = h.send(key(KeyCode::Enter));
    assert!(!fx.is_empty());
    assert!(!format!("{fx:?}").contains("TEST_PRIVATE_KEY"));
    assert_eq!(h.model().target(), Target::Chat);
    assert_eq!(h.model().editor.text(), "");
}

#[test]
fn plan_steps_render_without_committing_and_disappear_after_leaving() {
    use arbitrate_tools::tools::plan::{Status, Step};
    let mut h = product();
    let effects = submit(&mut h, "plan it");
    let [Effect::Prepare(id, _)] = effects.as_slice() else {
        panic!()
    };
    h.send(Msg::Prepared(*id, Ok(Default::default())));
    h.send(Msg::Started(*id, Ok("plan it".into())));
    h.send(Msg::ModeChanged(Mode::Execute, Ok(())));
    let effects = h.send(
        CoreMsg::AgentEvent(arbitrate_agent::Event::PlanStepUpdated {
            steps: vec![Step {
                text: "active-task".into(),
                status: Status::InProgress,
            }],
            current_idx: 0,
        })
        .into(),
    );
    assert!(effects.is_empty());
    h.render();
    let visible = |h: &TestHarness<Model>| {
        h.screen_buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    assert!(visible(&h).contains("active-task"));
    h.send(Msg::ModeChanged(Mode::Ask, Ok(())));
    h.render();
    assert!(!visible(&h).contains("active-task"));
}

#[test]
fn abandoned_review_cannot_steer_a_later_prompt_or_reopen_a_picker() {
    use arbitrate_tui::{ports::CommandResult, review::Outcome};
    let mut h = product();
    let effects = submit(&mut h, "/code-review --fix main");
    let [Effect::Command(id, _)] = effects.as_slice() else {
        panic!("{effects:?}")
    };
    let effects = submit(&mut h, "different task");
    assert!(effects.iter().any(|e| matches!(e, Effect::Prepare(..))));
    let late = h.send(Msg::CommandDone(
        *id,
        Ok(CommandResult::Review(Outcome::Prompt {
            text: "obsolete".into(),
            notice: None,
        })),
    ));
    assert!(late.is_empty(), "{late:?}");
    assert_eq!(h.model().target(), Target::Chat);
}

#[test]
fn old_distillation_result_is_inert_after_new_user_input() {
    let mut h = product();
    let work = submit(&mut h, "/distill");
    let [Effect::Command(id, _), Effect::Command(..)] = work.as_slice() else {
        panic!("{work:?}")
    };
    submit(&mut h, "new request");
    assert!(
        h.send(Msg::CommandDone(*id, Err("old error".into())))
            .is_empty()
    );
}

#[test]
fn review_branch_escape_keeps_stream_and_chat_draft_intact() {
    use arbitrate_tui::{
        menu::Choice,
        ports::{CommandResult, Prepared},
        review::Outcome,
    };
    let mut h = product();
    // Enter Phase::Streaming first so Esc in branch entry is tested during an active stream.
    let fx = submit(&mut h, "active turn");
    let [Effect::Prepare(turn_id, _)] = fx.as_slice() else {
        panic!("{fx:?}")
    };
    h.send(Msg::Prepared(*turn_id, Ok(Prepared::default())));
    h.send(Msg::Started(*turn_id, Ok("active turn".into())));
    assert!(h.model().busy());

    let work = submit(&mut h, "/code-review thorough --comment");
    let [Effect::Command(id, _)] = work.as_slice() else {
        panic!()
    };
    h.send(paste("draft"));
    h.send(Msg::CommandDone(
        *id,
        Ok(CommandResult::Review(Outcome::Choices(vec![Choice {
            id: "type-branch".into(),
            description: "branch".into(),
        }]))),
    ));
    h.send(key(KeyCode::Enter));
    assert_eq!(h.model().target(), Target::Branch);
    h.send(paste("branch-a"));
    let fx = h.send(key(KeyCode::Esc));
    assert!(!fx.iter().any(|e| matches!(e, Effect::Cancel)));
    assert!(h.model().busy());
    assert_eq!(h.model().editor.text(), "draft");
}

#[test]
fn session_switch_is_a_barrier_for_review_paste_and_exit() {
    use arbitrate_tui::ports::CommandResult;
    let mut h = product();
    let review = submit(&mut h, "/review main");
    let [Effect::Command(old, _)] = review.as_slice() else {
        panic!()
    };
    let switch = submit(&mut h, "/new");
    let [Effect::CancelCommand(expired), Effect::Command(id, _)] = switch.as_slice() else {
        panic!("{switch:?}")
    };
    assert_eq!(expired, old);
    h.send(paste("unexpected"));
    assert!(h.model().editor.text().is_empty());
    assert!(
        h.send(Msg::CommandDone(*old, Err("late".into())))
            .is_empty()
    );
    let stop = h.send(CoreMsg::ExternalCancel.into());
    assert!(
        matches!(stop.as_slice(),[Effect::CancelCommand(n)] if n==id),
        "{stop:?}"
    );
    let switch = CommandResult::Switch(
        Box::new(Startup {
            interactive: true,
            ..Default::default()
        }),
        vec![],
    );
    let done = h.send(Msg::CommandDone(*id, Ok(switch)));
    assert!(done.iter().any(|e| matches!(e, Effect::Clear)));
    assert!(matches!(done.last(), Some(Effect::Quit)));
}
#[test]
fn cancelled_compaction_waits_for_failure_before_unlocking_input() {
    let mut h = product();
    let switch = submit(&mut h, "/compact");
    let [Effect::Command(id, _)] = switch.as_slice() else {
        panic!()
    };
    assert!(matches!(h.send(key(KeyCode::Esc)).as_slice(),[Effect::CancelCommand(n)] if n==id));
    h.send(paste("discarded"));
    assert!(h.model().editor.text().is_empty());
    assert!(matches!(
        h.send(Msg::CommandDone(*id, Err("cancelled".into())))
            .as_slice(),
        [Effect::Commit(_)]
    ));
    h.send(paste("next"));
    assert_eq!(h.model().editor.text(), "next");
}

#[test]
fn product_overlays_resize_and_restore_the_active_plan_in_both_themes() {
    use arbitrate_agent::distill::Candidate;
    use arbitrate_tools::{
        callbacks::{ApprovalRequest, AskQuestion, QuestionOption},
        tools::plan::{Status, Step},
    };
    use arbitrate_tui::{
        elm::{PendingApproval, PendingBatchAsk},
        markdown::ThemeKind,
        ports::CommandResult,
    };
    use tokio::sync::oneshot;
    fn check(h: &mut TestHarness<Model>, expected: &str, hidden: &str) {
        for width in [40, 80, 120, 40] {
            h.resize(width, 18);
            h.send(CoreMsg::Resize { width, height: 18 }.into());
            h.render();
            h.assert_no_line_overflow();
            let screen = h.render_to_string();
            assert!(
                screen.contains(expected) && !screen.contains(hidden),
                "{expected} {width}: {screen}"
            );
        }
    }
    for theme in [ThemeKind::Dark, ThemeKind::Light] {
        let mut h = harness(Startup {
            interactive: true,
            theme: Some(theme),
            plan: Some((
                vec![Step {
                    text: "active-plan 中文".into(),
                    status: Status::InProgress,
                }],
                Some(0),
            )),
            ..Default::default()
        });
        h.model_mut().start.status.mode = Mode::Execute;
        check(&mut h, "active-plan", "review-entry");
        submit(&mut h, "/help commands");
        check(&mut h, "/branch", "active-plan");
        h.send(key(KeyCode::Esc));
        let (reply, _rx) = oneshot::channel();
        h.send(
            CoreMsg::ApprovalRequested(PendingApproval {
                request: ApprovalRequest {
                    kind: "edit".into(),
                    path: Some("file.txt".into()),
                    command: None,
                    diff: Some("--- a/file.txt\n+++ b/file.txt\n@@ -1 +1 @@\n-old\n+新".into()),
                    summary: "Confirm edit".into(),
                },
                reply,
            })
            .into(),
        );
        check(&mut h, "edit", "active-plan");
        h.send(key(KeyCode::Esc));
        let (reply, _batch) = oneshot::channel();
        h.send(
            CoreMsg::BatchAskRequested(PendingBatchAsk {
                questions: vec![AskQuestion {
                    id: "q".into(),
                    header: None,
                    prompt: "Choose 中文".into(),
                    multi_select: false,
                    options: vec![QuestionOption {
                        id: "one".into(),
                        label: "One".into(),
                        preview: Some("preview 中文".into()),
                        description: None,
                    }],
                }],
                reply,
                progress: Default::default(),
            })
            .into(),
        );
        check(&mut h, "Choose", "active-plan");
        h.send(key(KeyCode::Esc));
        let fx = submit(&mut h, "/distill");
        let [Effect::Command(id, _), ..] = fx.as_slice() else {
            panic!("{fx:?}")
        };
        h.send(Msg::CommandDone(
            *id,
            Ok(CommandResult::Memory(vec![Candidate {
                name: "review-entry".into(),
                tagline: "中文".into(),
                content: "long body".repeat(40),
                tags: vec![],
            }])),
        ));
        check(&mut h, "review-entry", "active-plan");
        h.send(key(KeyCode::Char('q')));
        check(&mut h, "active-plan", "review-entry");
    }
}

#[test]
fn a_queued_turn_waits_for_the_help_panel_to_close() {
    let mut h = product();
    let effects = submit(&mut h, "first");
    let [Effect::Prepare(id, _)] = effects.as_slice() else {
        panic!()
    };
    h.send(Msg::Prepared(*id, Ok(Default::default())));
    h.send(Msg::Started(*id, Ok("first".into())));
    submit(&mut h, "queued");
    submit(&mut h, "/keys");
    assert_eq!(h.model().target(), Target::Help);
    let fx = h.send(Msg::Idle(h.model().streaming_turn().unwrap(), 2));
    assert!(!fx.iter().any(|e| matches!(e, Effect::Prepare(..))));
    let fx = h.send(key(KeyCode::Esc));
    assert!(
        fx.iter()
            .any(|e| matches!(e,Effect::Prepare(_,s) if s.text=="queued"))
    );
}

#[test]
fn review_completion_queries_on_space_and_tab_but_never_submits_by_itself() {
    use arbitrate_tui::{
        menu::Choice,
        ports::{CommandRequest, CommandResult},
        review::Outcome,
    };
    for code in [KeyCode::Char(' '), KeyCode::Tab] {
        let mut h = product();
        h.send(paste("/review"));
        let fx = h.send(key(code));
        let [Effect::Command(id, CommandRequest::Review(_))] = fx.as_slice() else {
            panic!("{fx:?}")
        };
        let choices = || {
            Ok(CommandResult::Review(Outcome::Choices(vec![Choice {
                id: "branch:main".into(),
                description: "main".into(),
            }])))
        };
        h.send(Msg::CommandDone(*id, choices()));
        assert_eq!(h.model().target(), Target::Picker);
        let next = h.send(key(KeyCode::Enter));
        assert!(
            matches!(next.as_slice(),[Effect::Command(_,CommandRequest::Review(request))] if request.target==arbitrate_tui::review::Target::Branch("main".into()))
        );
        assert!(h.model().editor.text().is_empty());
        let mut h = product();
        let fx = h.send(paste("/review "));
        let [Effect::Command(id, _)] = fx.as_slice() else {
            panic!()
        };
        h.send(key(KeyCode::Backspace));
        assert!(h.send(Msg::CommandDone(*id, choices())).is_empty());
        assert_eq!(h.model().target(), Target::Chat);
        let fx = h.send(key(KeyCode::Char(' ')));
        let [Effect::Command(id, _)] = fx.as_slice() else {
            panic!()
        };
        let generic = Outcome::Prompt {
            text: "fallback".into(),
            notice: None,
        };
        assert!(
            h.send(Msg::CommandDone(*id, Ok(CommandResult::Review(generic))))
                .is_empty()
        );
        assert!(!h.model().busy());
    }
}
#[test]
fn settings_during_attachment_preparation_wait_until_dispatch_or_cancellation() {
    use arbitrate_tui::msg::Setting;
    for cancelled in [true, false] {
        let mut h = product();
        let fx = submit(&mut h, "look at @photo.png");
        let [Effect::Prepare(id, _)] = fx.as_slice() else {
            panic!()
        };
        let fx = submit(&mut h, "/model other-model");
        assert!(!fx.iter().any(|e| matches!(e, Effect::Set(_))), "{fx:?}");
        let next = if cancelled {
            h.send(key(KeyCode::Esc))
        } else {
            let effects = h.send(Msg::Prepared(*id, Ok(Default::default())));
            assert!(matches!(effects.as_slice(), [Effect::Dispatch(..)]));
            h.send(Msg::Started(*id, Ok("look".into())))
        };
        assert!(
            next.iter()
                .any(|e| matches!(e,Effect::Set(Setting::Model(value)) if value=="other-model")),
            "{next:?}"
        );
    }
}

#[test]
fn switching_sessions_retains_a_running_upgrade_and_its_single_completion() {
    use arbitrate_tui::{ports::CommandResult, render::Block};
    let mut h = product();
    let work = submit(&mut h, "/upgrade --dry-run");
    let [_, Effect::Command(id, _)] = work.as_slice() else {
        panic!()
    };
    let switch = submit(&mut h, "/new");
    let [Effect::Command(sid, _)] = switch.as_slice() else {
        panic!()
    };
    let next = Startup {
        interactive: true,
        session_id: "new".into(),
        ..Default::default()
    };
    let fx = h.send(Msg::CommandDone(
        *sid,
        Ok(CommandResult::Switch(Box::new(next), vec![])),
    ));
    assert!(
        !fx.iter()
            .any(|e| matches!(e,Effect::CancelCommand(n) if n==id))
    );
    assert!(matches!(
        submit(&mut h, "/upgrade").as_slice(),
        [Effect::Commit(_)]
    ));
    let done = || {
        Msg::CommandDone(
            *id,
            Ok(CommandResult::Blocks(vec![Block::Notice("done".into())])),
        )
    };
    assert!(matches!(h.send(done()).as_slice(),[Effect::Commit(Block::Notice(s))] if s=="done"));
    assert!(h.send(done()).is_empty());
}

#[test]
fn delayed_distillation_never_intercepts_secret_input() {
    use arbitrate_tui::ports::CommandResult;
    let mut h = product();
    let distill = submit(&mut h, "/distill");
    let [Effect::Command(id, _), _] = distill.as_slice() else {
        panic!()
    };
    submit(&mut h, "/setup");
    h.send(key(KeyCode::Enter));
    assert_eq!(h.model().target(), Target::Secret);
    h.send(Msg::CommandDone(
        *id,
        Ok(CommandResult::Memory(vec![
            arbitrate_agent::distill::Candidate {
                name: "review".into(),
                tagline: "test".into(),
                content: "note".into(),
                tags: vec![],
            },
        ])),
    ));
    assert_eq!(h.model().target(), Target::Secret);
    h.model_mut().start.log_keys = true;
    assert!(h.send(key(KeyCode::Char('y'))).is_empty());
}

#[test]
fn inline_picker_renders_the_active_input_row_and_keeps_narrow_overlays_within_width() {
    let mut h = harness(Startup {
        interactive: true,
        ..Default::default()
    });
    h.resize(40, 14);
    h.send(
        CoreMsg::Resize {
            width: 40,
            height: 14,
        }
        .into(),
    );
    h.send(paste("/memory "));
    assert_eq!(h.model().target(), Target::Picker);
    h.render();
    h.assert_no_line_overflow();
    let screen = h.render_to_string();
    assert!(
        screen.contains("▌ /memory "),
        "inline picker must show active editor row:\n{screen}"
    );
    h.send(key(KeyCode::Esc));
    h.model_mut().editor.set(String::new());

    submit(&mut h, "/setup");
    h.send(key(KeyCode::Enter));
    assert_eq!(h.model().target(), Target::Secret);
    h.send(paste(&"x".repeat(60)));
    h.render();
    h.assert_no_line_overflow();
    let secret_screen = h.render_to_string();
    assert!(secret_screen.contains("▌ •••"), "{secret_screen}");
    h.send(key(KeyCode::Esc));
}

#[test]
fn bare_hooks_defaults_to_list_subcommand() {
    use arbitrate_tui::ports::CommandRequest;
    let mut h = product();
    let fx = submit(&mut h, "/hooks");
    assert!(
        matches!(
            fx.as_slice(),
            [Effect::Command(_, CommandRequest::Buffered { verb, args })]
                if verb == "hooks" && args == &["list"]
        ),
        "{fx:?}"
    );
}

#[test]
fn after_prepare_settings_flush_before_queued_turn_when_prepare_fails() {
    use arbitrate_tui::msg::Setting;
    let mut h = product();
    let first = submit(&mut h, "first");
    let [Effect::Prepare(id1, _)] = first.as_slice() else {
        panic!("{first:?}")
    };
    submit(&mut h, "second");
    assert!(submit(&mut h, "/model next-model").is_empty());
    let fx = h.send(Msg::Prepared(*id1, Err("attachment failed".into())));
    let set_pos = fx
        .iter()
        .position(|e| matches!(e, Effect::Set(Setting::Model(m)) if m == "next-model"));
    let prep_pos = fx.iter().position(|e| matches!(e, Effect::Prepare(..)));
    assert!(
        matches!((set_pos, prep_pos), (Some(s), Some(p)) if s < p),
        "expected Effect::Set before queued Effect::Prepare: {fx:?}"
    );
}

#[test]
fn idle_sync_error_reconciles_status_and_blocks_queued_prepare() {
    use arbitrate_tui::{
        ports::{IdleSync, Prepared},
        render::Block,
    };
    let mut h = product();
    let fx = submit(&mut h, "first");
    let [Effect::Prepare(id, _)] = fx.as_slice() else {
        panic!("{fx:?}")
    };
    h.send(Msg::Prepared(*id, Ok(Prepared::default())));
    h.send(Msg::Started(*id, Ok("first".into())));
    submit(&mut h, "queued");
    h.model_mut().start.status.model = "wrong-model".into();
    let fx = h.send(Msg::IdleSynced(
        h.model().streaming_turn().unwrap(),
        2,
        IdleSync {
            model: "real-model".into(),
            effort: "max".into(),
            error: Some("invalid model".into()),
        },
    ));
    assert_eq!(h.model().start.status.model, "real-model");
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::Commit(Block::Error(s)) if s.contains("invalid model")))
    );
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::Prepare(..))),
        "must not dispatch queued turn with mismatched model: {fx:?}"
    );
}
