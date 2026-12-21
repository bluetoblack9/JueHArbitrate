use std::{path::Path, sync::Arc};

use arbitrate_tools::{
    callbacks::{ApprovalDecision, ApprovalRequest, AskAnswer, AskQuestion, QuestionOption},
    cancel::CancelSource,
    permission::{Action, Display, Kind, Policy, Preference, Workflow},
};
use arbitrate_tui::{
    elm::{BatchProgress, CoreMsg, PendingApproval, PendingBatchAsk, PendingSingleAsk},
    loop_driver::{ChannelApprovalAdapter, TurnCancelSlot},
    markdown::ThemeKind,
    modal::Modals,
    msg::Target,
};
use crossterm::event::{KeyCode as Code, KeyEvent, KeyModifiers as Mods};
use tokio::sync::{mpsc, oneshot};

fn key(ui: &mut Modals, code: Code) -> bool {
    let exit = ui.key(KeyEvent::new(code, Mods::NONE));
    for reply in ui.take_replies() {
        reply.send();
    }
    exit
}

fn rows(ui: &Modals, width: u16, height: u16) -> Vec<String> {
    ui.lines(width, height, ThemeKind::Dark)
        .into_iter()
        .map(|line| line.to_string())
        .collect()
}

fn question(id: &str, multi_select: bool, preview: Option<String>) -> AskQuestion {
    AskQuestion {
        id: id.into(),
        header: Some(id.into()),
        prompt: format!("Choose {id}"),
        multi_select,
        options: vec![
            QuestionOption {
                id: "one".into(),
                label: "First".into(),
                description: Some("first description".into()),
                preview,
            },
            QuestionOption {
                id: "two".into(),
                label: "Second".into(),
                description: None,
                preview: None,
            },
        ],
    }
}

fn single(ui: &mut Modals, question: AskQuestion) -> oneshot::Receiver<AskAnswer> {
    let (reply, answer) = oneshot::channel();
    ui.push(CoreMsg::SingleAskRequested(PendingSingleAsk {
        question,
        reply,
    }));
    answer
}

fn batch(
    ui: &mut Modals,
    questions: Vec<AskQuestion>,
) -> (BatchProgress, oneshot::Receiver<Vec<AskAnswer>>) {
    let (reply, answer) = oneshot::channel();
    let progress = BatchProgress::default();
    ui.push(CoreMsg::BatchAskRequested(PendingBatchAsk {
        questions,
        progress: progress.clone(),
        reply,
    }));
    (progress, answer)
}

fn approval(ui: &mut Modals, diff: String) -> oneshot::Receiver<ApprovalDecision> {
    let (reply, answer) = oneshot::channel();
    ui.push(CoreMsg::ApprovalRequested(PendingApproval {
        request: ApprovalRequest {
            kind: "edit".into(),
            path: Some(Path::new("fixture.txt").into()),
            command: None,
            diff: Some(diff),
            summary: "Change outside workspace".into(),
        },
        reply,
    }));
    answer
}

#[test]
fn approval_scroll_is_bounded_and_preserves_pending_decision() {
    let mut ui = Modals::default();
    let diff = [
        "--- a/fixture.txt".into(),
        "+++ b/fixture.txt".into(),
        "@@ -1 +1 @@".into(),
        "-old".into(),
        "+new".into(),
    ]
    .into_iter()
    .chain((0..40).map(|i| format!(" context {i}")))
    .collect::<Vec<_>>()
    .join("\n");
    let mut answer = approval(&mut ui, diff);
    let start = rows(&ui, 100, 40);
    let top = start.join("\n");
    assert!(
        top.contains("edit") && top.contains("fixture.txt") && top.contains("outside workspace")
    );
    assert!(top.contains("1 hunks · +1 -1"));
    assert!(top.contains("top of diff") && top.contains("lines below"));

    let colors = |theme| {
        ui.lines(100, 40, theme)
            .iter()
            .filter(|line| matches!(line.to_string().as_str(), "-old" | "+new"))
            .map(|line| line.spans[0].style.fg.or(line.style.fg))
            .collect::<Vec<_>>()
    };
    let dark = colors(ThemeKind::Dark);
    assert_eq!(dark.len(), 2);
    assert!(dark.iter().all(Option::is_some));
    assert_ne!(dark[0], dark[1]);
    assert_ne!(dark, colors(ThemeKind::Light));

    for _ in 0..70 {
        key(&mut ui, Code::Char('j'));
    }
    let end = rows(&ui, 100, 40);
    let bottom = end.join("\n");
    assert_eq!(start.len(), end.len());
    assert!(bottom.contains("end of diff") && bottom.contains("context 39"));
    assert!(answer.try_recv().is_err());
    key(&mut ui, Code::Char('k'));
    assert!(!rows(&ui, 100, 40).join("\n").contains("end of diff"));
    key(&mut ui, Code::Enter);
    assert_eq!(answer.try_recv().unwrap(), ApprovalDecision::AllowOnce);
}

#[test]
fn approval_ctrl_c_queues_denial_before_exit() {
    let mut ui = Modals::default();
    let mut answer = approval(&mut ui, "@@ -1 +1 @@\n-old\n+new".into());
    let view = rows(&ui, 100, 40).join("\n");
    assert!(view.contains("-old") && view.contains("+new"));
    assert!(!view.contains("top of diff") && !view.contains("lines below"));

    assert!(ui.key(KeyEvent::new(Code::Char('c'), Mods::CONTROL)));
    assert!(answer.try_recv().is_err());
    for reply in ui.take_replies() {
        reply.send();
    }
    assert!(matches!(
        answer.try_recv().unwrap(),
        ApprovalDecision::Deny { .. }
    ));
    assert_eq!(ui.target(), None);
}

#[tokio::test]
async fn approval_keys_control_only_the_requested_policy_grant() {
    let (_cancel, signal) = CancelSource::new();
    let (send, mut pending) = mpsc::channel(4);
    let callback = Arc::new(ChannelApprovalAdapter::new(
        send,
        TurnCancelSlot::new(signal),
    ));
    let policy = Policy::new(std::env::temp_dir(), Preference::Ask).unwrap();
    policy.set_approval_callback(Some(callback));
    let bash = Action {
        kind: Kind::Bash,
        path: None,
        command: Some("printf fixture".into()),
        read_only: false,
        display: Display::default(),
    };
    let memory = Action {
        kind: Kind::MemoryRemember,
        display: Display {
            memory_name: Some("fixture".into()),
            ..Display::default()
        },
        ..bash.clone()
    };
    let mut ui = Modals::default();
    for (action, response, allowed) in [
        (&bash, Code::Char('y'), true),
        (&bash, Code::Char('a'), true),
        (&memory, Code::Char('n'), false),
    ] {
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::join!(policy.check(action), async {
                ui.push(CoreMsg::ApprovalRequested(pending.recv().await.unwrap()));
                key(&mut ui, response);
            })
            .0
        })
        .await
        .unwrap();
        assert_eq!(result.is_ok(), allowed);
    }
    assert!(policy.always_allowed(Kind::Bash));
    assert!(!policy.always_allowed(Kind::MemoryRemember));
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), policy.check(&bash))
            .await
            .unwrap()
            .is_ok()
    );
    assert!(pending.try_recv().is_err());
    policy.set_pref(Preference::Ask);
    assert!(!policy.always_allowed(Kind::Bash));
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        tokio::join!(policy.check(&bash), async {
            ui.push(CoreMsg::ApprovalRequested(pending.recv().await.unwrap()));
            key(&mut ui, Code::Char('a'));
        })
    })
    .await
    .unwrap();
    assert!(result.is_ok());
    policy.set_workflow(Workflow::PlanAnalyze);
    assert!(!policy.always_allowed(Kind::Bash));
}

#[test]
fn multi_select_replies_in_option_order_and_uses_cursor_without_checks() {
    let mut ui = Modals::default();
    let mut answer = single(&mut ui, question("multi", true, None));
    key(&mut ui, Code::Down);
    key(&mut ui, Code::Char(' '));
    key(&mut ui, Code::Up);
    key(&mut ui, Code::Char(' '));
    key(&mut ui, Code::Enter);
    assert_eq!(answer.try_recv().unwrap().chosen_ids, ["one", "two"]);

    let mut answer = single(&mut ui, question("shortcut", true, None));
    key(&mut ui, Code::Down);
    key(&mut ui, Code::Enter);
    assert_eq!(answer.try_recv().unwrap().chosen_ids, ["two"]);
}

#[test]
fn other_is_exclusive_and_rejects_blank_text() {
    let mut ui = Modals::default();
    let mut answer = single(&mut ui, question("multi", true, None));
    key(&mut ui, Code::Char(' '));
    key(&mut ui, Code::Down);
    key(&mut ui, Code::Down);
    key(&mut ui, Code::Char(' '));
    key(&mut ui, Code::Enter);
    ui.paste("  ");
    key(&mut ui, Code::Enter);
    assert!(answer.try_recv().is_err());

    key(&mut ui, Code::Esc);
    assert_eq!(ui.target(), Some(Target::Single));
    key(&mut ui, Code::Enter);
    ui.paste("  新答案  ");
    key(&mut ui, Code::Enter);
    assert_eq!(
        answer.try_recv().unwrap(),
        AskAnswer {
            free_text: "新答案".into(),
            chosen_ids: vec![],
            cancelled: false
        }
    );
}

#[test]
fn batch_publishes_progress_and_cancels_only_unanswered_items() {
    let mut ui = Modals::default();
    let (progress, mut answer) = batch(
        &mut ui,
        vec![
            question("first topic", true, None),
            question("second topic", true, None),
            question("third topic", false, None),
        ],
    );
    key(&mut ui, Code::Down);
    key(&mut ui, Code::Char(' '));
    key(&mut ui, Code::Enter);
    let state = progress.finish_cancelled(3);
    assert_eq!(state[0].chosen_ids, ["two"]);
    assert!(state[1..].iter().all(|answer| answer.cancelled));
    let view = rows(&ui, 100, 40).join("\n");
    assert!(view.contains("2 of 3"));
    assert!(view.contains("first topic") && view.contains("Second"));
    assert!(view.contains("second topic") && view.contains("third topic"));
    assert!(view.contains("▸ [ ] First"));
    assert!(answer.try_recv().is_err());
    key(&mut ui, Code::Esc);
    assert_eq!(answer.try_recv().unwrap(), state);
}

#[test]
fn queued_batches_keep_their_own_progress_and_priority() {
    let mut ui = Modals::default();
    let mut single_reply = single(&mut ui, question("single", false, None));
    let (_, mut first) = batch(
        &mut ui,
        vec![
            question("first", false, None),
            question("first follow-up", false, None),
        ],
    );
    key(&mut ui, Code::Down);
    key(&mut ui, Code::Enter);

    let (second_progress, mut second) = batch(&mut ui, vec![question("second", false, None)]);
    drop(approval(&mut ui, String::new()));
    ui.prune();
    assert_eq!(ui.target(), Some(Target::Batch));
    assert!(second_progress.finish_cancelled(1)[0].cancelled);
    let mut approval_reply = approval(&mut ui, String::new());
    assert_eq!(ui.target(), Some(Target::Approval));
    key(&mut ui, Code::Esc);
    assert!(matches!(
        approval_reply.try_recv().unwrap(),
        ApprovalDecision::Deny { .. }
    ));

    key(&mut ui, Code::Enter);
    let first = first.try_recv().unwrap();
    assert_eq!(first[0].chosen_ids, ["two"]);
    assert_eq!(first[1].chosen_ids, ["one"]);
    assert!(!rows(&ui, 100, 40).join("\n").contains("1 of 1"));
    key(&mut ui, Code::Down);
    key(&mut ui, Code::Enter);
    assert_eq!(second.try_recv().unwrap()[0].chosen_ids, ["two"]);
    assert_eq!(ui.target(), Some(Target::Single));
    key(&mut ui, Code::Esc);
    assert!(single_reply.try_recv().unwrap().cancelled);
    assert_eq!(ui.target(), None);
}

#[test]
fn preview_moves_to_second_column_at_100_and_clears_after_selection_changes() {
    let mut ui = Modals::default();
    let _answer = single(
        &mut ui,
        question("preview", false, Some("片段 content".into())),
    );
    let narrow = rows(&ui, 99, 50);
    let wide = rows(&ui, 100, 50);
    let preview_row = |lines: &[String]| {
        lines
            .iter()
            .position(|line| line.contains("片段 content"))
            .unwrap()
    };
    let other_row = |lines: &[String]| {
        lines
            .iter()
            .position(|line| line.contains("Other"))
            .unwrap()
    };
    assert!(preview_row(&narrow) > other_row(&narrow));
    assert!(preview_row(&wide) < other_row(&wide));

    key(&mut ui, Code::Down);
    assert!(!rows(&ui, 100, 50).join("\n").contains("片段 content"));
    key(&mut ui, Code::Down);
    assert!(!rows(&ui, 99, 50).join("\n").contains("片段 content"));
}

#[test]
fn preview_caps_both_dimensions_once_and_respects_terminal_cells() {
    let mut ui = Modals::default();
    let preview = std::iter::once("界".repeat(81))
        .chain((2..=13).map(|i| format!("preview row {i}")))
        .collect::<Vec<_>>()
        .join("\n");
    let _answer = single(&mut ui, question("preview", false, Some(preview)));
    let lines = ui.lines(400, 40, ThemeKind::Dark);
    let view = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(view.contains(&"界".repeat(80)));
    assert!(!view.contains(&"界".repeat(81)));
    assert!(view.contains("preview row 12") && !view.contains("preview row 13"));
    assert_eq!(view.matches("[truncated]").count(), 1);

    for width in [17, 99, 100] {
        let lines = ui.lines(width, 40, ThemeKind::Light);
        assert!(lines.iter().all(|line| line.width() <= usize::from(width)));
    }
}

#[test]
fn approval_reaches_last_diff_line_in_a_short_viewport() {
    let mut ui = Modals::default();
    let _answer = approval(&mut ui, (0..40).map(|i| format!("line {i}\n")).collect());
    for _ in 0..60 {
        ui.key_with_height(KeyEvent::new(Code::Char('j'), Mods::NONE), 9);
    }
    let last = rows(&ui, 100, 9).join("\n");
    assert!(last.contains("line 39") && last.contains("end of diff"));
    ui.key_with_height(KeyEvent::new(Code::Char('k'), Mods::NONE), 9);
    assert!(!rows(&ui, 100, 9).join("\n").contains("end of diff"));
}

#[test]
fn proposal_approval_reports_the_chosen_level_for_single_and_batch_requests() {
    let proposal = AskQuestion {
        id: String::new(),
        header: None,
        prompt: "Fixture\n\nPlan:\n  1. Check the fixture".into(),
        multi_select: false,
        options: [
            ("approve", "Go ahead — ask per call"),
            ("approve_batch", "Go ahead — auto-approve per step"),
            ("adjust", "Adjust"),
            ("cancel", "Cancel /plan"),
        ]
        .into_iter()
        .map(|(id, label)| QuestionOption {
            id: id.into(),
            label: label.into(),
            description: None,
            preview: None,
        })
        .collect(),
    };
    let mut ui = Modals::default();
    let mut answer = single(&mut ui, proposal.clone());
    ui.key(KeyEvent::new(Code::Enter, Mods::NONE));
    let [reply] = ui.take_replies().try_into().unwrap();
    assert_eq!(reply.plan_approval(), Some(false));
    reply.send();
    assert_eq!(answer.try_recv().unwrap().chosen_ids, ["approve"]);

    let (_, mut answer) = batch(&mut ui, vec![proposal]);
    key(&mut ui, Code::Down);
    ui.key(KeyEvent::new(Code::Enter, Mods::NONE));
    let [reply] = ui.take_replies().try_into().unwrap();
    assert_eq!(reply.plan_approval(), Some(true));
    reply.send();
    assert_eq!(answer.try_recv().unwrap()[0].chosen_ids, ["approve_batch"]);
}

#[test]
fn a_key_for_a_closed_approval_never_authorizes_the_next_request() {
    use arbitrate_tui::{
        model::{Model, Startup},
        msg::{Effect, Msg},
        test_driver::TestHarness,
    };
    let mut h = TestHarness::new(
        80,
        24,
        1,
        Model::new(Startup {
            interactive: true,
            ..Default::default()
        }),
    );
    let mut request = || {
        let (reply, rx) = oneshot::channel();
        h.send(
            CoreMsg::ApprovalRequested(PendingApproval {
                request: ApprovalRequest {
                    kind: "edit".into(),
                    path: None,
                    command: None,
                    diff: None,
                    summary: "change".into(),
                },
                reply,
            })
            .into(),
        );
        rx
    };
    let first = request();
    let mut second = request();
    h.render();
    drop(first);
    let yes = || Msg::from(CoreMsg::Key(KeyEvent::new(Code::Char('y'), Mods::NONE)));
    let effects = h.send(yes());
    assert!(!effects.iter().any(|e| matches!(e, Effect::Reply(_))));
    assert!(matches!(
        second.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    h.render();
    assert!(h.send(yes()).iter().any(|e| matches!(e, Effect::Reply(_))));
}

#[test]
fn short_inline_preview_keeps_the_selected_choice_and_preview_text() {
    let mut ui = Modals::default();
    let mut q = question("choice", false, Some("preview text".into()));
    q.options.extend(q.options.clone());
    let _answer = single(&mut ui, q);
    let lines = rows(&ui, 80, 6);
    let screen = lines.join("\n");
    assert!(
        lines.len() <= 6 && screen.contains("First") && screen.contains("preview text"),
        "{screen}"
    );
}

#[test]
fn ctrl_c_on_single_and_batch_cancels_without_quitting_while_approval_quits() {
    use arbitrate_tui::{
        model::{Model, Startup},
        msg::{Effect, Msg, Target},
        test_driver::TestHarness,
    };
    let ctrl_c = KeyEvent::new(Code::Char('c'), Mods::CONTROL);
    let mut ui = Modals::default();
    let mut single_rx = single(&mut ui, question("pick one", false, None));
    assert!(
        !ui.key(ctrl_c),
        "Ctrl+C on single question must cancel without quitting"
    );
    for reply in ui.take_replies() {
        reply.send();
    }
    assert!(single_rx.try_recv().unwrap().cancelled);

    let (_, mut batch_rx) = batch(
        &mut ui,
        vec![question("q1", false, None), question("q2", false, None)],
    );
    key(&mut ui, Code::Enter);
    assert!(
        !ui.key(ctrl_c),
        "Ctrl+C mid-batch must cancel remaining questions without quitting"
    );
    for reply in ui.take_replies() {
        reply.send();
    }
    let answers = batch_rx.try_recv().unwrap();
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0].chosen_ids, ["one"]);
    assert!(!answers[0].cancelled);
    assert!(answers[1].cancelled);

    let mut approval_rx = approval(&mut ui, String::new());
    assert!(ui.key(ctrl_c), "Ctrl+C on approval must deny and quit");
    for reply in ui.take_replies() {
        reply.send();
    }
    assert!(matches!(
        approval_rx.try_recv().unwrap(),
        ApprovalDecision::Deny { .. }
    ));

    // Rebound Action::Interrupt (ctrl+q) must also work on Approval inside Model.
    let mut warnings = Vec::new();
    let (keys, ok) = arbitrate_core::keymap::load_bytes(
        b"[bindings]\ninterrupt = \"ctrl+q\"\n",
        "",
        &mut warnings,
    );
    assert!(ok, "{}", String::from_utf8_lossy(&warnings));
    let mut h = TestHarness::new(
        80,
        24,
        1,
        Model::new(Startup {
            interactive: true,
            keys: Some(std::sync::Arc::new(keys)),
            ..Default::default()
        }),
    );
    let (reply, mut rx) = oneshot::channel();
    h.send(
        CoreMsg::ApprovalRequested(PendingApproval {
            request: ApprovalRequest {
                kind: "bash".into(),
                path: None,
                command: Some("echo hi".into()),
                diff: None,
                summary: "run".into(),
            },
            reply,
        })
        .into(),
    );
    assert_eq!(h.model().target(), Target::Approval);
    let fx = h.send(Msg::from(CoreMsg::Key(KeyEvent::new(
        Code::Char('q'),
        Mods::CONTROL,
    ))));
    assert!(fx.iter().any(|e| matches!(e, Effect::Quit)));
    for effect in fx {
        if let Effect::Reply(r) = effect {
            r.send();
        }
    }
    assert!(matches!(
        rx.try_recv().unwrap(),
        ApprovalDecision::Deny { .. }
    ));
}

#[test]
fn ctrl_v_and_empty_paste_trigger_clipboard_in_askuser_other_editor() {
    use arbitrate_tui::{
        model::{Model, Startup},
        msg::{Effect, Msg, Target},
        ports::Clipboard,
        test_driver::TestHarness,
    };
    let mut h = TestHarness::new(
        80,
        24,
        1,
        Model::new(Startup {
            interactive: true,
            ..Default::default()
        }),
    );
    let (reply, mut rx) = oneshot::channel();
    h.send(
        CoreMsg::SingleAskRequested(PendingSingleAsk {
            question: question("custom", false, None),
            reply,
        })
        .into(),
    );
    assert_eq!(h.model().target(), Target::Single);
    // Navigate to Other (2 options -> index 2) and open free-text editor.
    h.send(Msg::from(CoreMsg::Key(KeyEvent::new(
        Code::Down,
        Mods::NONE,
    ))));
    h.send(Msg::from(CoreMsg::Key(KeyEvent::new(
        Code::Down,
        Mods::NONE,
    ))));
    h.send(Msg::from(CoreMsg::Key(KeyEvent::new(
        Code::Enter,
        Mods::NONE,
    ))));
    let fx = h.send(Msg::from(CoreMsg::Key(KeyEvent::new(
        Code::Char('v'),
        Mods::CONTROL,
    ))));
    let Some(Effect::Capture(id)) = fx.iter().find(|e| matches!(e, Effect::Capture(_))) else {
        panic!("expected Effect::Capture for Ctrl+V in Other editor: {fx:?}");
    };
    h.send(Msg::Captured(
        *id,
        Some(Clipboard::Text("pasted answer".into())),
    ));
    let fx = h.send(Msg::from(CoreMsg::Key(KeyEvent::new(
        Code::Enter,
        Mods::NONE,
    ))));
    for effect in fx {
        if let Effect::Reply(r) = effect {
            r.send();
        }
    }
    let ans = rx.try_recv().unwrap();
    assert_eq!(ans.free_text, "pasted answer");
}

#[test]
fn model_end_to_end_proposal_approval_distinguishes_per_call_and_per_step() {
    use arbitrate_agent::Event;
    use arbitrate_tui::{
        model::{Model, Startup},
        msg::{Effect, Msg},
        ports::Prepared,
        render::Block,
        test_driver::TestHarness,
    };
    let proposal = || AskQuestion {
        id: String::new(),
        header: None,
        prompt: "Summary\n\nPlan:\n  1. Step one".into(),
        multi_select: false,
        options: [
            ("approve", "Go ahead — ask per call"),
            ("approve_batch", "Go ahead — auto-approve per step"),
            ("adjust", "Adjust"),
            ("cancel", "Cancel /plan"),
        ]
        .into_iter()
        .map(|(id, label)| QuestionOption {
            id: id.into(),
            label: label.into(),
            description: None,
            preview: None,
        })
        .collect(),
    };
    for (choose_batch, expected) in [
        (false, "plan approved — ask per call"),
        (true, "plan approved — auto-approve per active step"),
    ] {
        let mut h = TestHarness::new(
            80,
            24,
            1,
            Model::new(Startup {
                interactive: true,
                ..Default::default()
            }),
        );
        // Enter Phase::Streaming.
        let prep = h.send(Msg::from(CoreMsg::Paste("plan this".into())));
        let _ = prep;
        let fx = h.send(Msg::from(CoreMsg::Key(KeyEvent::new(
            Code::Enter,
            Mods::NONE,
        ))));
        let Some(Effect::Prepare(id, _)) = fx.iter().find(|e| matches!(e, Effect::Prepare(..)))
        else {
            panic!("{fx:?}");
        };
        h.send(Msg::Prepared(*id, Ok(Prepared::default())));
        h.send(Msg::Started(*id, Ok("plan this".into())));

        let (reply, mut rx) = oneshot::channel();
        h.send(
            CoreMsg::SingleAskRequested(PendingSingleAsk {
                question: proposal(),
                reply,
            })
            .into(),
        );
        if choose_batch {
            h.send(Msg::from(CoreMsg::Key(KeyEvent::new(
                Code::Down,
                Mods::NONE,
            ))));
        }
        let fx = h.send(Msg::from(CoreMsg::Key(KeyEvent::new(
            Code::Enter,
            Mods::NONE,
        ))));
        for effect in fx {
            if let Effect::Reply(r) = effect {
                r.send();
            }
        }
        let _ = rx.try_recv().unwrap();
        let out = h.send(Msg::from(CoreMsg::AgentEvent(
            Event::PlanProposalApproved {
                steps: vec!["Step one".into()],
            },
        )));
        assert!(
            out.iter()
                .any(|e| matches!(e, Effect::Commit(Block::Notice(s)) if s.contains(expected))),
            "expected {expected:?} in {out:?}"
        );
    }
}

#[tokio::test]
async fn saturated_channel_adapters_unblock_on_cancellation() {
    use arbitrate_tools::{
        askuser::SingleAskCallback,
        callbacks::{ApprovalCallback, AskUserCallback},
        cancel::CancelSource,
    };
    use arbitrate_tui::loop_driver::{
        ChannelApprovalAdapter, ChannelBatchAskAdapter, ChannelSingleAskAdapter, TurnCancelSlot,
    };
    use std::time::Duration;
    let (root, signal) = CancelSource::new();
    let slot = TurnCancelSlot::new(signal.clone());
    let (tx, _rx) = tokio::sync::mpsc::channel(4);
    let adapter = ChannelApprovalAdapter::new(tx.clone(), slot.clone());
    // Fill capacity-4 channel completely.
    for _ in 0..4 {
        let (reply, _) = oneshot::channel();
        tx.try_send(PendingApproval {
            request: ApprovalRequest {
                kind: "bash".into(),
                path: None,
                command: None,
                diff: None,
                summary: "fill".into(),
            },
            reply,
        })
        .unwrap();
    }
    let (single_tx, _single_rx) = tokio::sync::mpsc::channel(1);
    let single_adapter = ChannelSingleAskAdapter::new(single_tx, slot.clone());
    let (batch_tx, _batch_rx) = tokio::sync::mpsc::channel(1);
    let batch_adapter = ChannelBatchAskAdapter::new(batch_tx, slot);

    root.cancel();
    let req = ApprovalRequest {
        kind: "bash".into(),
        path: None,
        command: None,
        diff: None,
        summary: "blocked".into(),
    };
    let decision = tokio::time::timeout(Duration::from_secs(1), adapter.approve(&req))
        .await
        .unwrap();
    assert!(matches!(decision, Ok(ApprovalDecision::Deny { .. })));

    let q = question("q", false, None);
    let single_ans = tokio::time::timeout(Duration::from_secs(1), single_adapter.ask_one(&q))
        .await
        .unwrap()
        .unwrap();
    assert!(single_ans.cancelled);

    let qs = vec![question("q1", false, None), question("q2", false, None)];
    let batch_ans = tokio::time::timeout(Duration::from_secs(1), batch_adapter.ask(&qs))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(batch_ans.len(), 2);
    assert!(batch_ans.iter().all(|a| a.cancelled));
}
