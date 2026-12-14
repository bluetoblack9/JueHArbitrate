#[path = "support/http.rs"]
mod http;
mod support;
#[path = "support/tools.rs"]
mod tools;
use arbitrate_agent::{Agent, Event};
use http::*;
use support::*;
#[tokio::test]
async fn empty_vs_reasoning_only() {
    let s = Script::new(vec![vec![done("stop")], answer("ok")]);
    let a = Agent::new(s.config(), vec![]);
    let events = run(&a, "retry").await;
    assert_eq!(s.requests.lock().unwrap().len(), 2);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::MessageStart { .. }))
            .count(),
        1
    );
    assert_eq!(a.messages().len(), 2);
    let server = MockHttp::start(vec![sse(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hmm\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
    )]);
    let a = Agent::new(deep(&server), vec![]);
    let e = run(&a, "empty").await;
    assert!(
        matches!(e.last(),Some(Event::ErrorEvent{err}) if err.contains("empty response")),
        "{e:?}"
    );
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    assert_eq!(a.messages().len(), 1);
}
#[tokio::test]
async fn combined_http_ceiling() {
    let retry = Reply::Json {
        status: 503,
        body: "{}".into(),
    };
    let mut script = Vec::new();
    for _ in 0..2 {
        script.extend([
            retry.clone(),
            sse("data: [DONE]\n\n"),
            retry.clone(),
            response("", "stop"),
        ]);
    }
    script.push(response("must not run", "stop"));
    let server = MockHttp::start(script);
    let events = run(&Agent::new(deep(&server), vec![]), "ask").await;
    assert!(
        matches!(events.last(), Some(Event::ErrorEvent { .. })),
        "{events:?}"
    );
    assert_eq!(server.requests.lock().unwrap().len(), 8);
}

#[tokio::test(start_paused = true)]
async fn cancellation_during_backoff_never_attempts_the_next_request() {
    use std::time::Duration;
    let s = Script::new(vec![vec![done("stop")], answer("unexpected")]);
    let mut cfg = s.config();
    cfg.retry_backoff = Duration::from_secs(30);
    let a = Agent::new(cfg, vec![]);
    let (src, c) = arbitrate_tools::cancel::CancelSource::new();
    let mut rx = a.prompt("test", c).unwrap();
    while s.requests.lock().unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    src.cancel();
    let mut events = vec![];
    while let Some(e) = rx.recv().await {
        events.push(e)
    }
    assert!(matches!(
        events.last(),
        Some(Event::AgentEnd { turns: 0, .. })
    ));
    assert_eq!(s.requests.lock().unwrap().len(), 1);
    assert_eq!(a.messages().len(), 1);
}

#[tokio::test]
async fn provider_failure_after_partial_output_is_terminal() {
    let s = Script::new(vec![vec![
        arbitrate_llm::Event::TextDelta("partial".into()),
        arbitrate_llm::Event::ErrorEvent(arbitrate_llm::ProviderError::InvalidStream("offline")),
    ]]);
    let a = Agent::new(s.config(), vec![]);
    let events = run(&a, "test").await;
    assert!(matches!(events.last(),Some(Event::ErrorEvent{err}) if err.contains("offline")));
    assert_eq!(s.requests.lock().unwrap().len(), 1);
    assert_eq!(a.messages().len(), 1);
}

#[tokio::test]
async fn same_poll_cancel_and_provider_error_is_clean_cancellation() {
    use arbitrate_agent::{AgentConfig, Lane};
    use arbitrate_tools::cancel::CancelSource;
    use std::sync::Arc;

    struct CancelAndFail(CancelSource);
    impl arbitrate_llm::Provider for CancelAndFail {
        fn name(&self) -> &str {
            "cancel-and-fail"
        }
        fn chat_stream<'a>(
            &'a self,
            _: &'a arbitrate_llm::ChatRequest,
            _: tokio::sync::watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            self.0.cancel();
            Box::pin(async { Err(arbitrate_llm::ProviderError::Cancelled) })
        }
    }

    let (source, cancel) = CancelSource::new();
    let fixture = tools::Fixture::new(&[]);
    let policy = fixture.bridge.policy.clone();
    policy.set_pre_approved(true);
    let (_dir, session_tools) = fixture.build().await;
    let resources = session_tools.tools.clone();
    let mut cfg = AgentConfig::new(Lane::Provider(Arc::new(CancelAndFail(source))), "model");
    cfg.tools = Some(session_tools);
    let agent = Agent::new(cfg, vec![]);
    let mut rx = agent.prompt("cancel race", cancel).unwrap();
    let mut events = vec![];
    while let Some(e) = rx.recv().await {
        events.push(e);
    }
    assert!(
        matches!(
            events.last(),
            Some(Event::AgentEnd {
                turns: 0,
                tool_calls: 0,
                ..
            })
        ),
        "{events:?}"
    );
    assert!(!events.iter().any(|e| matches!(e, Event::ErrorEvent { .. })));
    assert!(!policy.pre_approved());
    assert_eq!(agent.messages().len(), 1);
    let _ = resources.shutdown().await;
}
