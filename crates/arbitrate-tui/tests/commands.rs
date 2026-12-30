use arbitrate_core::keymap::{KeyMap, load_bytes};
use arbitrate_tui::{
    commands::{lookup, menu_commands},
    elm::CoreMsg,
    filepicker::{CommandMenu, MenuAction},
    input::Editor,
    menu::{Choice, Help, Pick, Picker, choices, models, picker_request},
    model::{Mode, Model, Startup},
    msg::{Effect, Msg, Setting, Target},
    ports::CommandRequest,
    render::Block,
    review,
    test_driver::TestHarness,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const EXPECTED: &[(&str, &[&str], bool)] = &[
    ("/help", &["/?"], false),
    ("/keys", &[], false),
    ("/clear", &["/new"], true),
    ("/model", &[], false),
    ("/exit", &["/quit", "/q"], false),
    ("/effort", &[], false),
    ("/yolo", &[], false),
    ("/plan", &[], false),
    ("/goal", &[], false),
    ("/review", &[], false),
    ("/code-review", &[], false),
    ("/branch", &[], true),
    ("/compact", &[], true),
    ("/distill", &[], true),
    ("/skill", &[], false),
    ("/skills", &[], false),
    ("/memory", &[], false),
    ("/hooks", &[], false),
    ("/steer", &["/s"], false),
    ("/setup", &[], true),
    ("/lang", &[], false),
    ("/diagnose", &[], false),
    ("/upgrade", &[], true),
    ("/checkpoints", &[], false),
    ("/agents", &[], false),
    ("/worktrees", &[], false),
    ("/restore", &[], false),
    ("/undo", &[], false),
    ("/redo", &[], false),
];

#[test]
fn menu_and_lookup_cover_all_commands_in_specification_order() {
    let commands = menu_commands();
    assert_eq!(commands.len(), EXPECTED.len());
    for (entry, &(name, aliases, idle)) in commands.iter().zip(EXPECTED) {
        assert_eq!(entry.name, name);
        assert_eq!(entry.aliases, aliases);
        for input in std::iter::once(name).chain(aliases.iter().copied()) {
            let command = lookup(input).expect("registered spelling");
            assert_eq!(command.name, name);
            assert_eq!(command.idle, idle, "{input}");
        }
    }
    assert!(lookup("/ski").is_none());
    assert!(lookup("/unregistered").is_none());
    assert!(lookup("help").is_none());
}

fn enter(h: &mut TestHarness<Model>) -> Vec<Effect> {
    h.send(CoreMsg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)).into())
}

fn submit(h: &mut TestHarness<Model>, text: &str) -> Vec<Effect> {
    let effects = h.send(CoreMsg::Paste(text.into()).into());
    assert!(effects.is_empty(), "paste of {text:?} produced {effects:?}");
    enter(h)
}

fn product(streaming: bool) -> TestHarness<Model> {
    let mut h = TestHarness::new(
        80,
        24,
        1,
        Model::new(Startup {
            interactive: true,
            ..Default::default()
        }),
    );
    if streaming {
        let effects = submit(&mut h, "start");
        let [Effect::Prepare(id, _)] = effects.as_slice() else {
            panic!("expected a turn to start: {effects:?}");
        };
        h.send(Msg::Prepared(*id, Ok(Default::default())));
        h.send(Msg::Started(*id, Ok("start".into())));
        assert!(h.model().busy());
    }
    h
}

#[test]
fn every_command_spelling_dispatches_locally_from_idle_and_streaming_input() {
    use CommandRequest as Request;

    for &(name, aliases, idle) in EXPECTED {
        for spelling in std::iter::once(name).chain(aliases.iter().copied()) {
            for streaming in [false, true] {
                let mut h = product(streaming);
                let args = match name {
                    "/help" => " commands",
                    "/model" => " custom-model",
                    "/effort" => " none",
                    "/review" => " high",
                    "/code-review" => " max --fix --comment main",
                    "/skill" => " drafts list",
                    "/skills" => " --used",
                    "/memory" => " se",
                    "/hooks" => " aud",
                    "/restore" => " 2 --force",
                    "/undo" | "/redo" => " 记录.md -f",
                    "/distill" | "/upgrade" => " --dry-run",
                    "/lang" => " en",
                    "/worktrees" => " ignored",
                    _ => "",
                };
                let text = format!("{spelling}{args}");
                let mut effects = submit(&mut h, &text);
                if name == "/hooks" {
                    assert!(effects.is_empty());
                    assert_eq!(h.model().editor.text(), "/hooks audit ");
                    effects = enter(&mut h);
                } else if name == "/memory" {
                    assert!(effects.is_empty());
                    assert_eq!(h.model().editor.text(), "/memory search ");
                    effects = submit(&mut h, "词条");
                }
                let fx = effects.as_slice();
                let mut target = Target::Chat;
                let routed = if streaming && idle {
                    matches!(fx, [Effect::Commit(Block::Notice(message))] if message.contains("wait"))
                } else {
                    match name {
                        "/help" | "/keys" => {
                            target = Target::Help;
                            fx.is_empty()
                        }
                        "/setup" => {
                            target = Target::Picker;
                            fx.is_empty()
                        }
                        "/clear" | "/branch" | "/compact" => {
                            matches!(fx, [Effect::Command(_, Request::Session(verb))] if *verb == name)
                        }
                        "/exit" => matches!(fx, [Effect::Quit]),
                        "/model" => {
                            matches!(fx, [Effect::Set(Setting::Model(id))] if id == "custom-model")
                        }
                        "/effort" => {
                            matches!(fx, [Effect::Set(Setting::Effort(value))] if value.is_empty())
                        }
                        "/plan" => matches!(fx, [Effect::ChangeMode(Mode::Analyze)]),
                        "/yolo" => matches!(fx, [Effect::ChangeMode(Mode::Yolo)]),
                        "/goal" => {
                            matches!(fx, [Effect::Commit(Block::Notice(message))] if message.contains("no active goal"))
                        }
                        "/review" | "/code-review" => {
                            let thorough = name == "/code-review";
                            let effort = if thorough {
                                review::Effort::Thorough
                            } else {
                                review::Effort::Quick
                            };
                            let branch = if thorough { "main" } else { "high" };
                            matches!(fx, [Effect::Command(_, Request::Review(request))]
                                if request.effort == effort && request.fix == thorough && request.comment == thorough
                                    && request.target == review::Target::Branch(branch.into()))
                        }
                        "/distill" => matches!(
                            fx,
                            [Effect::Command(_, Request::DistillSkills { preview: true })]
                        ),
                        "/skill" | "/memory" | "/hooks" => {
                            let expected: &[&str] = match name {
                                "/skill" => &["drafts", "list"],
                                "/memory" => &["search", "词条"],
                                _ => &["audit"],
                            };
                            matches!(fx, [Effect::Command(_, Request::Buffered { verb, args })] if verb == &name[1..] && args == expected)
                        }
                        "/skills" => matches!(fx, [Effect::Command(_, Request::SkillsUsed)]),
                        "/steer" => {
                            matches!(fx, [Effect::Commit(Block::Error(message))] if message.contains("nothing to steer"))
                        }
                        "/lang" => {
                            matches!(fx, [Effect::Command(_, Request::Language(lang))] if lang == "en")
                        }
                        "/diagnose" => matches!(
                            fx,
                            [Effect::Command(
                                _,
                                Request::Diagnose {
                                    mode: Mode::Ask,
                                    ..
                                }
                            )]
                        ),
                        "/upgrade" => {
                            matches!(fx, [Effect::Commit(Block::Notice(_)), Effect::Command(_, Request::Upgrade(opts))] if opts.dry_run && !opts.allow_dev)
                        }
                        "/checkpoints" | "/restore" | "/undo" | "/redo" => {
                            let expected: &[&str] = match name {
                                "/checkpoints" => &[],
                                "/restore" => &["2", "--force"],
                                _ => &["记录.md", "-f"],
                            };
                            matches!(fx, [Effect::Command(_, Request::Checkpoint { verb, args })] if *verb == name && args == expected)
                        }
                        "/worktrees" => matches!(fx, [Effect::Command(_, Request::Worktrees)]),
                        "/agents" => {
                            matches!(
                                fx,
                                [Effect::Command(
                                    _,
                                    Request::Agents(arbitrate_tui::ports::AgentsQuery::Session)
                                )]
                            )
                        }
                        _ => panic!("missing dispatch expectation for {name}"),
                    }
                };
                assert!(routed, "{text:?}, streaming={streaming}: {fx:?}");
                assert_eq!(
                    h.model().target(),
                    target,
                    "{text:?}, streaming={streaming}"
                );
                assert_eq!(
                    h.model().editor.text(),
                    "",
                    "{text:?}, streaming={streaming}"
                );
                if streaming {
                    let after = h.send(Msg::Idle(h.model().streaming_turn().unwrap(), 1));
                    assert!(
                        !after.iter().any(|effect| matches!(
                            effect,
                            Effect::Prepare(..) | Effect::Dispatch(..)
                        )),
                        "{text:?} reached the agent after the stream: {after:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn invalid_command_arguments_are_consumed_without_starting_a_turn() {
    for (input, hint, idle_only) in [
        ("/effort low", "/effort", false),
        ("/lang invalid-language", "invalid-language", false),
        ("/code-review high max", "Effort already set", false),
        ("/code-review one two", "Unexpected argument", false),
        ("/code-review --bogus", "--bogus", false),
        ("/skill use ", "missing skill name", false),
        ("/distill --bogus", "/distill", true),
        ("/upgrade --bogus", "/upgrade", true),
    ] {
        for streaming in [false, true] {
            let mut h = product(streaming);
            let effects = submit(&mut h, input);
            if streaming && idle_only {
                assert!(
                    matches!(effects.as_slice(), [Effect::Commit(Block::Notice(message))] if message.contains("wait")),
                    "{input}: {effects:?}"
                );
            } else {
                assert!(
                    matches!(effects.as_slice(), [Effect::Commit(Block::Error(message))] if message.contains(hint)),
                    "{input}: {effects:?}"
                );
            }
            assert_eq!(h.model().target(), Target::Chat);
            assert_eq!(h.model().editor.text(), "");
            if streaming {
                let after = h.send(Msg::Idle(h.model().streaming_turn().unwrap(), 1));
                assert!(
                    !after
                        .iter()
                        .any(|effect| matches!(effect, Effect::Prepare(..) | Effect::Dispatch(..))),
                    "{input:?} reached the agent after the stream: {after:?}"
                );
            }
        }
    }
}

#[test]
fn skill_name_completion_waits_for_the_task_before_submitting() {
    use arbitrate_state::skill::{SkillSet, parse};

    let mut skills = SkillSet::new();
    assert!(
        skills.add(
            parse(
                b"---\nname: doc-check\ndescription: Check documentation\n---\nRead the docs.\n",
                "test",
            )
            .unwrap(),
        )
    );
    let mut h = product(false);
    h.send(Msg::Switch(Box::new(Startup {
        interactive: true,
        skills: skills.into(),
        ..Default::default()
    })));
    assert!(submit(&mut h, "/skill use doc").is_empty());
    assert_eq!(h.model().editor.text(), "/skill use doc-check ");
    assert_eq!(h.model().target(), Target::Chat);
    assert!(!h.model().busy());
    assert!(matches!(
        submit(&mut h, "检查说明").as_slice(),
        [Effect::Prepare(_, submission)]
            if submission.text == "Please use the \"doc-check\" skill for the following task:\n\n检查说明"
    ));
}

#[test]
fn steer_spellings_submit_only_the_payload_and_wait_for_stream_drain() {
    for command in ["/steer", "/s"] {
        for streaming in [false, true] {
            let mut h = product(streaming);
            let mut effects = submit(&mut h, &format!("{command} new direction"));
            if streaming {
                assert!(matches!(effects.as_slice(), [Effect::Cancel]));
                effects = h.send(Msg::Idle(h.model().streaming_turn().unwrap(), 1));
            }
            let dispatch = if streaming {
                assert!(matches!(
                    effects.first(),
                    Some(Effect::Commit(Block::Notice(_)))
                ));
                &effects[1..]
            } else {
                effects.as_slice()
            };
            assert!(
                matches!(dispatch, [Effect::Prepare(_, submission)] if submission.text == "new direction"),
                "{command}, streaming={streaming}: {effects:?}"
            );
        }
    }
}

#[test]
fn command_tab_completes_a_common_prefix_before_accepting() {
    let mut editor = Editor::default();
    let mut menu = CommandMenu::new(menu_commands());
    editor.set("/ski".into());
    menu.update(editor.text());
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(menu.key(&mut editor, tab), MenuAction::Consumed);
    assert_eq!(editor.text(), "/skill");

    assert_eq!(
        menu.key(&mut editor, tab),
        MenuAction::Picker("skill-verb".into())
    );
    assert_eq!(editor.text(), "/skill ");

    editor.set("/?".into());
    menu.update(editor.text());
    assert_eq!(
        menu.key(&mut editor, tab),
        MenuAction::Picker("help-topic".into())
    );
    assert_eq!(editor.text(), "/help ");

    editor.set("/absent".into());
    menu.update(editor.text());
    assert_eq!(menu.key(&mut editor, tab), MenuAction::Bell);
    assert_eq!(editor.text(), "/absent");
}

#[test]
fn skill_picker_hands_off_to_unicode_name_then_closes_for_the_task() {
    let mut verbs = Picker::inline("skill-verb", choices("skill-verb", &[]), "", "/skill u")
        .expect("matching verbs");
    assert_eq!(verbs.accept(), Some(Pick::Fill("/skill use ".into())));
    assert!(!verbs.update("/skill use "));
    assert_eq!(picker_request("/skill use "), Some(("skill-name", "")));

    let skills = [Choice {
        id: "测试工具".into(),
        description: "辅助检查\n执行结果".into(),
    }];
    let mut names = Picker::inline(
        "skill-name",
        choices("skill-name", &skills),
        "",
        "/skill use 测",
    )
    .expect("matching skill name");
    assert_eq!(names.lines(1).len(), 1);
    assert!(names.lines(1)[0].contains("测试工具"));
    assert!(!names.lines(1)[0].contains('\n'));
    assert_eq!(
        names.accept(),
        Some(Pick::Fill("/skill use 测试工具 ".into()))
    );
    for draft in [
        "/skill use",
        "/skill use 测试工具 ",
        "/skill use 测试工具 检查结果",
    ] {
        assert!(!names.update(draft), "{draft}");
    }
    assert!(
        Picker::inline(
            "skill-name",
            choices("skill-name", &skills),
            "",
            "/skill use 无"
        )
        .is_none()
    );
}

#[test]
fn generic_verb_completion_preserves_space_for_arguments() {
    for (draft, expected) in [
        ("/memory SE", "/memory search "),
        ("/hooks tr", "/hooks trust "),
        ("/hooks li", "/hooks list "),
    ] {
        let (tag, _) = picker_request(draft).expect("registered picker");
        let mut picker = Picker::inline(tag, choices(tag, &[]), "", draft).expect("matching verbs");
        assert_eq!(picker.accept(), Some(Pick::Fill(expected.into())));
        assert!(!picker.update(expected));
    }
    assert_eq!(picker_request("/keys "), None);
    assert_eq!(picker_request("/setup "), None);
    assert_eq!(picker_request("/? "), Some(("help-topic", "")));
}

#[test]
fn direct_pickers_keep_the_current_setting_and_return_an_id() {
    let setup = Picker::new("setup-provider", choices("setup-provider", &[]), "gemini");
    assert!(!setup.is_inline());
    assert_eq!(setup.purpose(), "setup-provider");
    assert_eq!(setup.accept(), Some(Pick::Run("gemini".into())));

    let mut effort = Picker::new("effort", choices("effort", &[]), "high");
    assert_eq!(effort.accept(), Some(Pick::Run("high".into())));
    effort.move_down();
    effort.move_down();
    assert_eq!(effort.accept(), Some(Pick::Run("max".into())));
    effort.move_up();
    assert_eq!(effort.accept(), Some(Pick::Run("high".into())));
    assert_eq!(models("DeepSeek")[0].id, "deepseek-flash");
    assert_eq!(models("deepseek").len(), 1);
    assert!(models("compatible").is_empty());
}

#[test]
fn help_topics_share_the_registry_and_use_live_key_bindings() {
    let (keys, loaded) = load_bytes(
        b"[bindings]\ninterrupt = 'ctrl+x'\n",
        "bindings",
        &mut Vec::new(),
    );
    assert!(loaded);
    let keys_help = Help::new("keys", &keys, "dev").lines(200).join("\n");
    assert!(keys_help.contains("ctrl+x *"));
    assert!(!keys_help.contains("ctrl+c"));
    assert!(!keys_help.contains("/upgrade"));

    let commands_help = Help::new("commands", &keys, "dev").lines(200).join("\n");
    assert!(commands_help.contains("/quit") && commands_help.contains("/redo"));
    assert!(!commands_help.contains("ctrl+x"));

    let about = Help::new("about", &keys, "dev").lines(200).join("\n");
    assert!(about.contains("dev") && about.contains("MIT"));
    let fallback = Help::new("unknown", &keys, "dev").lines(200).join("\n");
    assert!(fallback.contains("/redo") && fallback.contains("ctrl+x *"));
}

#[test]
fn help_scroll_stays_within_visible_bounds_after_resize() {
    let mut help = Help::new("commands", &KeyMap::new_default(), "dev");
    let full = help.lines(200);
    assert_eq!(help.lines(3), full[..3]);
    assert!(help.scroll(KeyCode::Down, 3));
    assert_eq!(help.lines(3), full[1..4]);
    assert!(help.scroll(KeyCode::PageDown, 3));
    assert_eq!(help.lines(3), full[4..7]);
    assert!(help.scroll(KeyCode::End, 3));
    assert!(help.scroll(KeyCode::Down, 3));
    assert_eq!(help.lines(3), full[full.len() - 3..]);
    assert_eq!(help.lines(5), full[full.len() - 5..]);
    assert!(help.scroll(KeyCode::Home, 5));
    assert_eq!(help.lines(5), full[..5]);
    assert!(!help.scroll(KeyCode::Char('x'), 5));
    assert!(help.lines(0).is_empty());
}

#[test]
fn worktrees_discards_a_replaced_panel_result() {
    let mut h = product(true);
    let first = submit(&mut h, "/worktrees");
    let [Effect::Command(old, CommandRequest::Worktrees)] = first.as_slice() else {
        panic!("first worktree panel did not start");
    };
    let effects = submit(&mut h, "/worktrees");
    let [
        Effect::CancelCommand(cancelled),
        Effect::Command(new, CommandRequest::Worktrees),
    ] = effects.as_slice()
    else {
        panic!("replacement did not cancel old worktree panel: {effects:?}");
    };
    assert_eq!(cancelled, old);
    let result = |message: &str| {
        Ok(arbitrate_tui::ports::CommandResult::Blocks(vec![
            Block::Notice(message.into()),
        ]))
    };
    assert!(h.send(Msg::CommandDone(*old, result("stale"))).is_empty());
    assert!(matches!(
        h.send(Msg::CommandDone(*new, result("current"))).as_slice(),
        [Effect::Commit(Block::Notice(message))] if message == "current"
    ));
}

#[test]
fn agents_command_parses_flags_and_rejects_unknown_args() {
    use arbitrate_tui::ports::AgentsQuery;

    for streaming in [false, true] {
        for (input, expected) in [
            ("/agents", AgentsQuery::Session),
            ("/agents --all", AgentsQuery::All),
            ("/agents -a", AgentsQuery::All),
            ("/agents types", AgentsQuery::Types),
            ("/agents --all types", AgentsQuery::Types),
            ("/agents -a types", AgentsQuery::Types),
        ] {
            let mut h = product(streaming);
            let effects = submit(&mut h, input);
            assert!(
                matches!(
                    effects.as_slice(),
                    [Effect::Command(_, CommandRequest::Agents(q))] if *q == expected
                ),
                "{input}, streaming={streaming}: {effects:?}"
            );
            assert_eq!(h.model().target(), Target::Chat);
            assert_eq!(h.model().editor.text(), "");
        }

        for (input, bad_tok) in [
            ("/agents --bogus", "--bogus"),
            ("/agents foo bar", "foo"),
            ("/agents --all unknown", "unknown"),
        ] {
            let mut h = product(streaming);
            let effects = submit(&mut h, input);
            let want = format!("/agents: unknown arg {bad_tok} (only --all / -a / types)");
            assert!(
                matches!(
                    effects.as_slice(),
                    [Effect::Commit(Block::Error(msg))] if msg == &want
                ),
                "{input}, streaming={streaming}: {effects:?}"
            );
            assert_eq!(h.model().target(), Target::Chat);
            assert_eq!(h.model().editor.text(), "");
        }
    }
}

#[test]
fn agents_query_cancels_on_replacement_and_expire_queries() {
    use arbitrate_tui::ports::{AgentsQuery, CommandResult};

    // Replacement: issuing /agents while a previous /agents query is pending cancels the old one.
    let mut h = product(true);
    let first = submit(&mut h, "/agents");
    let [Effect::Command(old, CommandRequest::Agents(AgentsQuery::Session))] = first.as_slice()
    else {
        panic!("first /agents query did not start: {first:?}");
    };
    let replaced = submit(&mut h, "/agents --all");
    let [
        Effect::CancelCommand(cancelled),
        Effect::Command(new, CommandRequest::Agents(AgentsQuery::All)),
    ] = replaced.as_slice()
    else {
        panic!("replacement did not cancel old /agents query: {replaced:?}");
    };
    assert_eq!(cancelled, old);
    let ok_notice = |msg: &str| Ok(CommandResult::Blocks(vec![Block::Notice(msg.into())]));
    assert!(
        h.send(Msg::CommandDone(*old, ok_notice("stale")))
            .is_empty()
    );
    assert!(matches!(
        h.send(Msg::CommandDone(*new, ok_notice("fresh"))).as_slice(),
        [Effect::Commit(Block::Notice(msg))] if msg == "fresh"
    ));

    // expire_queries() on sending a user prompt cancels dangling Pending::Agents.
    let mut h = product(false);
    let first = submit(&mut h, "/agents types");
    let [Effect::Command(agents_id, CommandRequest::Agents(AgentsQuery::Types))] = first.as_slice()
    else {
        panic!("expected Pending::Agents: {first:?}");
    };
    let send_fx = submit(&mut h, "hello");
    assert!(
        send_fx
            .iter()
            .any(|e| matches!(e, Effect::CancelCommand(id) if id == agents_id)),
        "sending a prompt did not expire Pending::Agents: {send_fx:?}"
    );
    assert!(
        h.send(Msg::CommandDone(*agents_id, ok_notice("late")))
            .is_empty()
    );

    // expire_queries() on /branch, /compact, /clear cancels dangling Pending::Agents.
    for session_cmd in ["/branch", "/compact", "/clear"] {
        let mut h = product(false);
        let first = submit(&mut h, "/agents");
        let [Effect::Command(agents_id, CommandRequest::Agents(AgentsQuery::Session))] =
            first.as_slice()
        else {
            panic!("expected Pending::Agents: {first:?}");
        };
        let switch_fx = submit(&mut h, session_cmd);
        let [
            Effect::CancelCommand(expired),
            Effect::Command(_, CommandRequest::Session(verb)),
        ] = switch_fx.as_slice()
        else {
            panic!("{session_cmd} did not expire Pending::Agents: {switch_fx:?}");
        };
        assert_eq!(expired, agents_id);
        assert_eq!(*verb, session_cmd);
        assert!(
            h.send(Msg::CommandDone(*agents_id, ok_notice("late")))
                .is_empty()
        );
    }
}
