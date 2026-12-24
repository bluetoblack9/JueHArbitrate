#[path = "../../../tests/support/mock_http.rs"]
#[allow(dead_code)]
mod mock_http;

use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use arbitrate_agent::{
    Agent, AgentConfig, Event, Lane,
    agent::{Turn, TurnSink},
};
use arbitrate_llm::{OpenAiProvider, transport::TransportClient};
use arbitrate_tools::cancel::CancelSource;
use mock_http::{MockHttp, Reply};

const REQUEST_TIMEOUT: Duration = Duration::from_millis(400);

#[derive(Default)]
struct TimeoutSink(AtomicUsize);

impl TurnSink for TimeoutSink {
    fn commit(&self, _turn: Turn) -> Result<(), String> {
        Ok(())
    }

    fn timed_out(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Release(Arc<(Mutex<bool>, Condvar)>);

impl Drop for Release {
    fn drop(&mut self) {
        let (released, signal) = self.0.as_ref();
        *released.lock().unwrap() = true;
        signal.notify_all();
    }
}

fn provider(server: &MockHttp) -> Lane {
    Lane::Provider(Arc::new(
        OpenAiProvider::with_options(
            "sample".into(),
            format!("http://{}/chat/completions", server.addr)
                .parse()
                .unwrap(),
            TransportClient::new(Default::default(), false).unwrap(),
            REQUEST_TIMEOUT,
        )
        .unwrap(),
    ))
}

fn deepseek(server: &MockHttp) -> Lane {
    let client = arbitrate_deepseek::Client::with_options(
        "sample".into(),
        format!("http://{}", server.addr).parse().unwrap(),
        REQUEST_TIMEOUT,
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|_| async {});
    Lane::DeepSeek(Arc::new(client))
}

async fn run(lane: Lane, sink: Arc<TimeoutSink>) -> Vec<Event> {
    let mut cfg = AgentConfig::new(lane, "deepseek-flash");
    cfg.sink = Some(sink);
    let agent = Agent::new(cfg, Vec::new());
    let (_source, cancel) = CancelSource::new();
    let mut rx = agent.prompt("test timeout notification", cancel).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        events
    })
    .await
    .expect("mock provider turn must complete")
}

#[tokio::test]
async fn generic_provider_timeout_is_reported_before_and_after_headers() {
    for pause_body in [false, true] {
        let release = Release::default();
        let reply = if pause_body {
            Reply::PausedSse {
                first: "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n".into(),
                release: release.0.clone(),
            }
        } else {
            Reply::PausedHeaders {
                release: release.0.clone(),
            }
        };
        let server = MockHttp::start(vec![reply]);
        let sink = Arc::new(TimeoutSink::default());
        let events = run(provider(&server), sink.clone()).await;
        assert_eq!(server.requests.lock().unwrap().len(), 1);
        assert_eq!(sink.0.load(Ordering::Relaxed), 1);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::ErrorEvent { .. }))
        );
        assert_eq!(
            events.iter().any(
                |event| matches!(event, Event::MessageDelta { delta, .. } if delta == "partial")
            ),
            pause_body
        );
    }
}

#[tokio::test]
async fn deepseek_timeout_is_reported_once_after_both_attempts() {
    let release = Release::default();
    let reply = Reply::PausedHeaders {
        release: release.0.clone(),
    };
    let server = MockHttp::start(vec![reply.clone(), reply]);
    let sink = Arc::new(TimeoutSink::default());
    let events = run(deepseek(&server), sink.clone()).await;
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    assert_eq!(sink.0.load(Ordering::Relaxed), 1);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::ErrorEvent { .. }))
    );
}

#[tokio::test]
async fn deepseek_midstream_timeout_never_commits_the_partial_reply() {
    let release = Release::default();
    let server = MockHttp::start(vec![Reply::PausedSse {
        first: "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n".into(),
        release: release.0.clone(),
    }]);
    let sink = Arc::new(TimeoutSink::default());
    let events = run(deepseek(&server), sink.clone()).await;
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    assert_eq!(sink.0.load(Ordering::Relaxed), 1);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::MessageDelta { delta, .. } if delta == "partial"))
    );
    assert!(matches!(events.last(), Some(Event::ErrorEvent { .. })));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::TurnEnd { .. } | Event::AgentEnd { .. }))
    );
}

#[tokio::test]
async fn deepseek_successful_reopen_does_not_report_the_first_stream_timeout() {
    let release = Release::default();
    let server = MockHttp::start(vec![
        Reply::PausedSse {
            first: ": keepalive\n\n".into(),
            release: release.0.clone(),
        },
        Reply::Sse {
            chunks: vec![
                "data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into(),
            ],
            delay_ms: 0,
        },
    ]);
    let sink = Arc::new(TimeoutSink::default());
    let events = run(deepseek(&server), sink.clone()).await;
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    assert_eq!(sink.0.load(Ordering::Relaxed), 0);
    assert!(
        events.iter().any(
            |event| matches!(event, Event::MessageDelta { delta, .. } if delta == "recovered")
        )
    );
    assert!(matches!(events.last(), Some(Event::AgentEnd { .. })));
}

#[tokio::test]
async fn http_errors_and_transport_disconnects_do_not_report_timeout() {
    for reply in [
        Reply::Json {
            status: 504,
            body: "upstream timeout".into(),
        },
        Reply::Hangup,
    ] {
        let server = MockHttp::start(vec![reply]);
        let sink = Arc::new(TimeoutSink::default());
        let events = run(provider(&server), sink.clone()).await;
        assert_eq!(server.requests.lock().unwrap().len(), 1);
        assert_eq!(sink.0.load(Ordering::Relaxed), 0);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::ErrorEvent { .. }))
        );
    }
}
