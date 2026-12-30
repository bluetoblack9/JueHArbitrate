use arbitrate_agent::Event;
use arbitrate_tui::{
    elm::{AppModel, CoreMsg},
    model::{Model, Startup},
    msg::{Effect, Msg},
    ports::{PredictionToken, Prepared},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
fn key(k: KeyCode) -> Msg {
    Msg::Core(CoreMsg::Key(KeyEvent::new(k, KeyModifiers::NONE)))
}
fn predicted() -> (Model, u64, PredictionToken) {
    let mut model = Model::new(Startup {
        suggestions: true,
        session_id: "s".into(),
        ..Default::default()
    });
    model.update(key(KeyCode::Char('a')));
    let id = model
        .update(key(KeyCode::Enter))
        .into_iter()
        .find_map(|e| {
            if let Effect::Prepare(id, _) = e {
                Some(id)
            } else {
                None
            }
        })
        .unwrap();
    model.update(Msg::Prepared(
        id,
        Ok(Prepared {
            text: "a".into(),
            ..Default::default()
        }),
    ));
    model.update(Msg::Started(id, Ok("a".into())));
    for event in [
        Event::AgentStart,
        Event::TurnStart { index: 1 },
        Event::MessageEnd {
            message: arbitrate_core::types::Message {
                role: "assistant".into(),
                content: "reply".into(),
                ..Default::default()
            },
        },
        Event::TurnEnd {
            index: 1,
            tool_calls: 0,
            usage: Default::default(),
        },
        Event::AgentEnd {
            turns: 1,
            tool_calls: 0,
            usage: Default::default(),
        },
    ] {
        model.update(Msg::Core(CoreMsg::AgentEvent(event)));
    }
    let token = PredictionToken {
        session_id: "s".into(),
        turn_version: 7,
    };
    let seq = model
        .update(Msg::Idle(model.streaming_turn().unwrap(), 7))
        .into_iter()
        .find_map(|e| {
            if let Effect::Predict(seq) = e {
                Some(seq)
            } else {
                None
            }
        })
        .unwrap();
    (model, seq, token)
}
#[test]
fn write_is_a_barrier_and_does_not_resurrect_edited_suggestions() {
    let (mut m, id, t) = predicted();
    assert!(matches!(
        &m.update(Msg::Predicted(id, Some((t.clone(), "next".into()))))[..],
        [Effect::Record(..)]
    ));
    assert!(
        m.update(Msg::Predicted(id, Some((t, "repeat".into()))))
            .is_empty()
    );
    m.update(key(KeyCode::Char('x')));
    assert!(
        !m.update(key(KeyCode::Enter))
            .iter()
            .any(|e| matches!(e, Effect::Prepare(..)))
    );
    assert!(
        m.update(Msg::Recorded(id, true))
            .iter()
            .any(|e| matches!(e,Effect::Prepare(_,s) if s.text=="x"))
    );
    assert!(m.suggestion.is_none());
}
#[test]
fn editing_then_clearing_and_wrong_versions_invalidate_predictions() {
    for stale in 0..3 {
        let (mut m, id, mut t) = predicted();
        match stale {
            0 => t.session_id.push('x'),
            1 => t.turn_version += 1,
            _ => {
                m.update(key(KeyCode::Char('x')));
                m.update(key(KeyCode::Backspace));
            }
        }
        assert!(
            m.update(Msg::Predicted(id, Some((t, "next".into()))))
                .is_empty()
        );
    }
}
#[test]
fn tab_adopts_but_does_not_submit() {
    let (mut m, id, t) = predicted();
    m.update(Msg::Predicted(id, Some((t, "go on".into()))));
    m.update(Msg::Recorded(id, true));
    assert_eq!(m.suggestion.as_deref(), Some("go on"));
    let fx = m.update(key(KeyCode::Tab));
    assert_eq!(m.editor.text(), "go on");
    assert!(m.suggestion.is_none());
    assert!(!fx.iter().any(|e| matches!(e, Effect::Prepare(..))));
}
#[test]
fn switch_and_quit_wait_for_a_write() {
    for switch in [true, false] {
        let (mut m, id, t) = predicted();
        m.update(Msg::Predicted(id, Some((t, "next".into()))));
        let msg = if switch {
            Msg::Switch(Box::new(Startup {
                session_id: "new".into(),
                ..Default::default()
            }))
        } else {
            Msg::Core(CoreMsg::ExternalCancel)
        };
        assert!(!m.update(msg).iter().any(|e| matches!(e, Effect::Quit)));
        assert_eq!(m.start.session_id, "s");
        let fx = m.update(Msg::Recorded(id, true));
        if switch {
            assert_eq!(m.start.session_id, "new")
        } else {
            assert!(fx.iter().any(|e| matches!(e, Effect::Quit)))
        }
        assert!(m.suggestion.is_none());
    }
}

#[test]
fn write_acknowledgement_rechecks_both_token_fields() {
    for changed_session in [false, true] {
        let (mut m, id, t) = predicted();
        m.update(Msg::Predicted(id, Some((t, "stale".into()))));
        if changed_session {
            m.start.session_id.push('2');
        } else {
            m.start.turn_version += 1;
        }
        m.update(Msg::Recorded(id, true));
        assert!(m.suggestion.is_none());
    }
}

#[test]
fn second_enter_does_not_replace_the_submission_waiting_for_a_write() {
    let (mut m, id, t) = predicted();
    m.update(Msg::Predicted(id, Some((t, "stale".into()))));
    for c in ['x', 'y'] {
        m.update(key(KeyCode::Char(c)));
        m.update(key(KeyCode::Enter));
    }
    let fx = m.update(Msg::Recorded(id, true));
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::Prepare(_,s) if s.text=="x"))
    );
    assert_eq!(m.editor.text(), "y");
}

#[test]
fn command_dispatch_waits_for_a_pending_write() {
    use arbitrate_tui::{filepicker::MenuCommand, msg::Intent};
    let (mut m, id, t) = predicted();
    m.update(Msg::Predicted(id, Some((t, "stale".into()))));
    m.start.commands.push(MenuCommand {
        name: "/new".into(),
        ..Default::default()
    });
    m.update(CoreMsg::Paste("/new name".into()).into());
    let fx = m.update(key(KeyCode::Enter));
    assert!(!fx.iter().any(|e| matches!(e, Effect::Intent(_))));
    let fx = m.update(Msg::Recorded(id, true));
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::Intent(Intent::Command(c)) if c=="/new name"))
    );
}

#[test]
fn escape_cancels_a_pending_write_but_does_not_bypass_its_acknowledgement() {
    let (mut m, id, token) = predicted();
    m.update(Msg::Predicted(id, Some((token, "stale".into()))));
    let effects = m.update(key(KeyCode::Esc));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::CancelPrediction))
    );
    m.update(key(KeyCode::Char('x')));
    assert!(
        !m.update(key(KeyCode::Enter))
            .iter()
            .any(|e| matches!(e, Effect::Prepare(..)))
    );
    let effects = m.update(Msg::Recorded(id, false));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Prepare(_, s) if s.text == "x"))
    );
    assert!(m.suggestion.is_none());
}

#[test]
fn prediction_must_match_the_turn_that_scheduled_it_even_if_the_host_advanced() {
    let (mut m, id, mut token) = predicted();
    m.start.turn_version += 1;
    token.turn_version += 1;
    let fx = m.update(Msg::Predicted(id, Some((token, "other turn".into()))));
    assert!(!fx.iter().any(|e| matches!(e, Effect::Record(..))));
}
