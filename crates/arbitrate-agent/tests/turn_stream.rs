#[path = "support/http.rs"]
mod http;
mod support;
use arbitrate_agent::{Agent, AgentConfig, Event, Lane};
use http::*;
use std::sync::Arc;
use support::*;
#[tokio::test]
async fn no_unconfirmed_batch_in_history() {
    for finish in ["length", "stop", "stream_error: lost", "decode_error: bad"] {
        let s = Script::new(
            (0..2)
                .map(|_| vec![call("q", "write", "{}"), done(finish)])
                .collect(),
        );
        let a = Agent::new(s.config(), vec![]);
        let e = run(&a, "do").await;
        assert!(matches!(e.last(), Some(Event::ErrorEvent { .. })));
        assert_eq!(
            s.requests.lock().unwrap().len(),
            if finish.contains(':') { 2 } else { 1 }
        );
        assert_eq!(a.messages().len(), 1);
    }
}
#[tokio::test]
async fn raw_anthropic_tool_use_and_eof_are_not_tool_calls() {
    for tail in [
        "",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n",
    ] {
        let server = MockHttp::start(vec![sse(&format!(
            "data: {{\"type\":\"content_block_start\",\"index\":1,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"i\",\"name\":\"write\"}}}}\n\ndata: {{\"type\":\"content_block_stop\",\"index\":1}}\n\n{tail}"
        ))]);
        let provider =
            arbitrate_llm::AnthropicProvider::new(&format!("http://{}", server.addr), "key", false)
                .unwrap();
        let a = Agent::new(
            AgentConfig::new(Lane::Provider(Arc::new(provider)), "model"),
            vec![],
        );
        let events = run(&a, "one").await;
        assert!(
            matches!(events.last(),Some(Event::ErrorEvent{err}) if err.contains("finish")),
            "{events:?}"
        );
        assert_eq!(a.messages().len(), 1);
    }
}
#[tokio::test]
async fn refusal_discards_calls() {
    let server = MockHttp::start(vec![sse(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"t\"}]},\"finish_reason\":\"refusal\"}]}\n\ndata: [DONE]\n\n",
    )]);
    let a = Agent::new(deep(&server), vec![]);
    let e = run(&a, "ask").await;
    assert!(
        matches!(
            e.last(),
            Some(Event::AgentEnd {
                turns: 1,
                tool_calls: 0,
                ..
            })
        ),
        "{e:?}"
    );
    assert_eq!(
        a.messages()[1],
        msg("assistant", "[safety: 拒答（safety_check 命中）]")
    );
}

#[tokio::test]
async fn sparse_fragments_merge_in_index_order_and_do_not_leak_indices() {
    let server = MockHttp::start(vec![
        sse(concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":2000000000,\"id\":\"x\",\"function\":{\"name\":\"high\",\"arguments\":\"{\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"y\",\"function\":{\"name\":\"low\",\"arguments\":\"{}\"}},{\"index\":2000000000,\"function\":{\"arguments\":\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        )),
        response("done", "stop"),
    ]);
    let a = Agent::new(deep(&server), vec![]);
    let events = run(&a, "go").await;
    let h = a.messages();
    assert_eq!(h.len(), 5, "{events:?}");
    let calls = &h[1].tool_calls;
    assert_eq!(
        calls.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["low", "high"]
    );
    assert!(
        calls
            .iter()
            .all(|t| t.index.is_none() && t.arguments == "{}" && t.kind == "function")
    );
    assert_eq!((&h[2].tool_call_id[..], &h[3].tool_call_id[..]), ("y", "x"));
}
#[tokio::test]
async fn ambiguous_or_missing_call_identity_never_dispatches() {
    for (id, name) in [("same", "write"), ("", "write"), ("other", "")] {
        let s = Script::new(vec![vec![
            call("same", "read", "{}"),
            call(id, name, "{}"),
            done("tool_calls"),
        ]]);
        let a = Agent::new(s.config(), vec![]);
        let e = run(&a, "start").await;
        assert!(matches!(e.last(), Some(Event::ErrorEvent { .. })));
        assert!(!e.iter().any(|e| matches!(
            e,
            Event::ToolExecStart { .. } | Event::MessageEnd { .. } | Event::TurnEnd { .. }
        )));
        assert_eq!(a.messages().len(), 1);
    }
}
#[tokio::test]
async fn auto_continue_stops_at_length_with_a_committed_turn() {
    let s = Script::new(vec![
        answer("first"),
        vec![
            arbitrate_llm::Event::TextDelta("part".into()),
            done("length"),
        ],
    ]);
    let mut cfg = s.config();
    cfg.auto_continue = true;
    cfg.max_turns = 3;
    cfg.max_tokens = 4321;
    cfg.mode_label = "plan".into();
    let a = Agent::new(cfg, vec![]);
    let events = run(&a, "go").await;
    assert!(
        matches!(&events[events.len()-3..],[Event::ErrorEvent{err},Event::TurnEnd{index:1,..},Event::AgentEnd{turns:2,..}] if err.contains("4321"))
    );
    let h = a.messages();
    assert!(h[2].content.starts_with("continue\n\n[Mode: plan"));
    assert!(!h[2].content.contains("[Workflow:"));
    assert_eq!(h[3].content, "part");
    assert_eq!(s.requests.lock().unwrap().len(), 2);
}
