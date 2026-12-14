mod support;
use arbitrate_agent::{Agent, Event};
use arbitrate_core::types::ToolCall;
use support::*;
#[test]
fn reset_and_prediction_target_the_right_message() {
    let mut cfg = Script::new(vec![]).config();
    cfg.system_prompt = "frozen".into();
    let mut call = msg("assistant", "");
    call.tool_calls.push(ToolCall::default());
    let mut a = Agent::new(
        cfg,
        vec![msg("system", "old"), msg("assistant", "yes"), call],
    );
    a.attach_predicted_next("maybe").unwrap();
    let history = a.messages();
    assert_eq!(history[0], msg("system", "frozen"));
    assert_eq!(history[1].predicted_next, "maybe");
    assert!(history[2].predicted_next.is_empty());
    a.reset(vec![msg("system", "noise")]).unwrap();
    assert_eq!(a.messages(), vec![msg("system", "frozen")]);
}
#[tokio::test]
async fn mode_changes_only_the_next_user_suffix() {
    let s = Script::new(vec![answer("one"), answer("two")]);
    let mut a = Agent::new(s.config(), vec![]);
    let events = run(&a, "first").await;
    assert!(
        matches!(
            events.as_slice(),
            [
                Event::AgentStart,
                Event::TurnStart { index: 0 },
                Event::MessageStart { .. },
                Event::MessageDelta {
                    reasoning: false,
                    ..
                },
                Event::MessageEnd { .. },
                Event::TurnEnd { tool_calls: 0, .. },
                Event::AgentEnd { turns: 1, .. }
            ]
        ),
        "{events:?}"
    );
    let first = a.messages();
    assert_eq!(
        first[0].content,
        "first\n\n[Workflow: grep→read(offset,limit≤50). edit→read first.]"
    );
    a.set_mode_label("plan-analyze").unwrap();
    run(&a, "second").await;
    assert_eq!(&a.messages()[..2], first);
    assert!(a.messages()[2].content.contains("propose(problem, steps)"));
    assert_eq!(a.messages()[3].content, "two");
}
