mod support;
#[path = "support/tools.rs"]
mod tools;

use std::collections::BTreeMap;

use arbitrate_agent::friction::{Summary, ToolStat, fold};
use arbitrate_agent::{Agent, Event};
use arbitrate_core::types::{Message, ToolCall};
use arbitrate_tools::permission::Workflow;

fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: arguments.into(),
        ..ToolCall::default()
    }
}

fn assistant(tool_calls: Vec<ToolCall>) -> Message {
    Message {
        role: "assistant".into(),
        tool_calls,
        ..Message::default()
    }
}

fn result(id: &str, content: &str) -> Message {
    Message {
        role: "tool".into(),
        tool_call_id: id.into(),
        content: content.into(),
        ..Message::default()
    }
}

#[test]
fn counts_calls_and_canonical_repeats_in_transcript_order() {
    let messages = vec![
        result("shared", "tool error: permission denied: premature"),
        assistant(vec![
            call("shared", "read", r#"{"a":1,"b":2}"#),
            call("", "read", r#"{"b":2, "a":1}"#),
            call("other", "grep", r#"{"a":1,"b":2}"#),
        ]),
        result("shared", "tool error: permission denied: read"),
        result("", "tool error: unowned"),
        result("other", "output includes tool error: permission denied"),
        assistant(vec![
            call("shared", "write", "{broken"),
            call("last", "read", r#"{"b":2,"a":1}"#),
            call("", "write", "{broken"),
            call("", "write", "{distinct"),
        ]),
        result("shared", "tool error: permission changed"),
        result("last", "tool error: details include permission denied"),
        assistant(Vec::new()),
    ];
    let original = messages.clone();
    assert_eq!(
        fold(&messages),
        Summary {
            turns: 3,
            tool_calls: 7,
            tools: BTreeMap::from([
                (
                    "read".into(),
                    ToolStat {
                        calls: 3,
                        errors: 2,
                        denied: 1,
                        repeats: 2
                    }
                ),
                (
                    "grep".into(),
                    ToolStat {
                        calls: 1,
                        ..ToolStat::default()
                    }
                ),
                (
                    "write".into(),
                    ToolStat {
                        calls: 3,
                        errors: 1,
                        denied: 0,
                        repeats: 1
                    }
                ),
            ]),
        }
    );
    assert_eq!(messages, original);
}

#[test]
fn empty_transcript_serializes_empty_tool_map() {
    assert_eq!(
        serde_json::to_value(fold(&[])).unwrap(),
        serde_json::json!({"turns":0, "tool_calls":0, "tools":{}})
    );
}

#[tokio::test]
async fn counts_errors_denials_and_repeats_from_live_dispatch() {
    let (dir, tools) = tools::Fixture::new(&[]).build().await;
    tools.bridge.policy.set_workflow(Workflow::PlanAnalyze);
    let provider = support::Script::new(vec![
        vec![
            support::call(
                "write-1",
                "write",
                r#"{"path":"example.txt","content":"data"}"#,
            ),
            support::call("unknown-1", "no_such_tool", "{}"),
            support::call(
                "write-2",
                "write",
                r#"{"content":"data", "path":"example.txt"}"#,
            ),
            support::done("tool_calls"),
        ],
        support::answer("The permitted actions are complete."),
    ]);
    let mut config = provider.config();
    config.tools = Some(tools);
    let agent = Agent::new(config, Vec::new());
    let events = support::run(&agent, "Assess the changes.").await;
    assert!(matches!(
        events.last(),
        Some(Event::AgentEnd {
            turns: 2,
            tool_calls: 3,
            ..
        })
    ));
    assert!(!dir.0.join("example.txt").exists());
    assert_eq!(
        fold(&agent.messages()),
        Summary {
            turns: 2,
            tool_calls: 3,
            tools: BTreeMap::from([
                (
                    "no_such_tool".into(),
                    ToolStat {
                        calls: 1,
                        errors: 1,
                        ..ToolStat::default()
                    }
                ),
                (
                    "write".into(),
                    ToolStat {
                        calls: 2,
                        errors: 2,
                        denied: 2,
                        repeats: 1
                    }
                ),
            ]),
        }
    );
}
