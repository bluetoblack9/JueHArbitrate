#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::time::Duration;

use arbitrate_llm::transport::TransportClient;
use arbitrate_llm::{
    ChatRequest, CompatibleProvider, Event, OpenAiProvider, Provider, ProviderError,
};
use mock_http::{MockHttp, Reply};
use reqwest::Url;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use tokio::sync::watch;
use tokio::time::timeout;

const TARGET: &str = "/gateway/chat?lane=test";
const WAIT: Duration = Duration::from_secs(2);

fn provider(server: &MockHttp) -> CompatibleProvider {
    let inner = OpenAiProvider::with_options(
        "synthetic-compatible-key".into(),
        Url::parse(&format!("http://{}{TARGET}", server.addr)).unwrap(),
        TransportClient::new(HeaderMap::new(), false).unwrap(),
        Duration::from_secs(10),
    )
    .unwrap();
    CompatibleProvider::new("fixture-compatible".into(), inner)
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "fixture-model".into(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_tokens: 0,
        session_id: "fixture-session".into(),
    }
}

#[tokio::test]
async fn named_provider_streams_from_its_configured_endpoint() {
    let server = MockHttp::start(vec![Reply::Sse {
        chunks: vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n"
                .into(),
            "data: [DONE]\n\n".into(),
        ],
        delay_ms: 0,
    }]);
    let compatible = provider(&server);
    let provider: &dyn Provider = &compatible;
    assert_eq!(provider.name(), "fixture-compatible");

    let (_sender, cancel) = watch::channel(false);
    let request = request();
    let mut events = timeout(WAIT, provider.chat_stream(&request, cancel))
        .await
        .expect("stream startup timed out")
        .expect("stream startup failed");
    let event = timeout(WAIT, events.recv()).await.unwrap();
    assert!(matches!(event, Some(Event::TextDelta(text)) if text == "ok"));
    let event = timeout(WAIT, events.recv()).await.unwrap();
    assert!(matches!(event, Some(Event::TurnDone(done)) if done.finish_reason == "stop"));
    assert!(timeout(WAIT, events.recv()).await.unwrap().is_none());

    let recorded = server.requests.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let entry = &recorded[0];
    assert_eq!(entry.method, "POST");
    assert_eq!(entry.path, TARGET);
    let values = |name| {
        entry
            .headers
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.as_slice())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        values("authorization"),
        [b"Bearer synthetic-compatible-key"]
    );
    assert_eq!(values("x-opencode-session"), [b"fixture-session"]);
}

#[tokio::test]
async fn http_rejection_is_returned_at_stream_startup() {
    let server = MockHttp::start(vec![Reply::Json {
        status: 503,
        body: r#"{"error":{"message":"fixture unavailable"}}"#.into(),
    }]);
    let compatible = provider(&server);
    let provider: &dyn Provider = &compatible;
    let (_sender, cancel) = watch::channel(false);
    let request = request();
    let result = timeout(WAIT, provider.chat_stream(&request, cancel))
        .await
        .expect("stream startup timed out");

    assert!(matches!(
        result,
        Err(ProviderError::HttpStatus { status: 503 })
    ));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn keyless_compatible_endpoint_omits_authorization_header() {
    let server = MockHttp::start(vec![Reply::Sse {
        chunks: vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"local-ok\"},\"finish_reason\":\"stop\"}]}\n\n"
                .into(),
            "data: [DONE]\n\n".into(),
        ],
        delay_ms: 0,
    }]);
    let mut defaults = HeaderMap::new();
    defaults.insert(
        AUTHORIZATION,
        HeaderValue::from_static("Bearer inherited-default-secret"),
    );
    defaults.insert("x-fixture-default", HeaderValue::from_static("kept"));
    let inner = OpenAiProvider::with_options(
        String::new(),
        Url::parse(&format!("http://{}{TARGET}", server.addr)).unwrap(),
        TransportClient::new(defaults, false).unwrap(),
        Duration::from_secs(10),
    )
    .unwrap();
    let compatible = CompatibleProvider::new("local-ollama".into(), inner);
    let provider: &dyn Provider = &compatible;
    let (_sender, cancel) = watch::channel(false);
    let request = request();
    let mut events = timeout(WAIT, provider.chat_stream(&request, cancel))
        .await
        .expect("stream startup timed out")
        .expect("stream startup failed");

    let event = timeout(WAIT, events.recv()).await.unwrap();
    assert!(matches!(event, Some(Event::TextDelta(text)) if text == "local-ok"));
    let event = timeout(WAIT, events.recv()).await.unwrap();
    assert!(matches!(event, Some(Event::TurnDone(done)) if done.finish_reason == "stop"));
    assert!(timeout(WAIT, events.recv()).await.unwrap().is_none());

    let recorded = server.requests.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let entry = &recorded[0];
    assert!(
        !entry.headers.iter().any(|(key, _)| key == "authorization"),
        "expected no Authorization header for empty api_key even when TransportClient had defaults, got {:?}",
        entry.headers
    );
    assert!(
        entry
            .headers
            .iter()
            .any(|(key, value)| key == "x-fixture-default" && value == b"kept")
    );
    assert!(
        entry
            .headers
            .iter()
            .any(|(key, value)| key == "x-opencode-session" && value == b"fixture-session")
    );
}

#[tokio::test]
async fn keyed_compatible_endpoint_sends_own_bearer_and_strips_default_authorization() {
    let server = MockHttp::start(vec![Reply::Sse {
        chunks: vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"authed-ok\"},\"finish_reason\":\"stop\"}]}\n\n"
                .into(),
            "data: [DONE]\n\n".into(),
        ],
        delay_ms: 0,
    }]);
    let mut defaults = HeaderMap::new();
    defaults.insert(
        AUTHORIZATION,
        HeaderValue::from_static("Bearer inherited-default-secret"),
    );
    defaults.insert("x-fixture-default", HeaderValue::from_static("kept"));
    let inner = OpenAiProvider::with_options(
        "synthetic-compatible-key".into(),
        Url::parse(&format!("http://{}{TARGET}", server.addr)).unwrap(),
        TransportClient::new(defaults, false).unwrap(),
        Duration::from_secs(10),
    )
    .unwrap();
    let compatible = CompatibleProvider::new("fixture-compatible".into(), inner);
    let provider: &dyn Provider = &compatible;
    let (_sender, cancel) = watch::channel(false);
    let request = request();
    let mut events = timeout(WAIT, provider.chat_stream(&request, cancel))
        .await
        .expect("stream startup timed out")
        .expect("stream startup failed");

    let event = timeout(WAIT, events.recv()).await.unwrap();
    assert!(matches!(event, Some(Event::TextDelta(text)) if text == "authed-ok"));
    let event = timeout(WAIT, events.recv()).await.unwrap();
    assert!(matches!(event, Some(Event::TurnDone(done)) if done.finish_reason == "stop"));
    assert!(timeout(WAIT, events.recv()).await.unwrap().is_none());

    let recorded = server.requests.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let entry = &recorded[0];
    let auth_values: Vec<&[u8]> = entry
        .headers
        .iter()
        .filter(|(key, _)| key == "authorization")
        .map(|(_, value)| value.as_slice())
        .collect();
    assert_eq!(auth_values, [b"Bearer synthetic-compatible-key"]);
    assert!(
        entry
            .headers
            .iter()
            .any(|(key, value)| key == "x-fixture-default" && value == b"kept")
    );
}
