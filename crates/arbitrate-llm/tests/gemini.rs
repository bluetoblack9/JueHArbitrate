#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)]
#[path = "../../../tests/support/provider_messages.rs"]
mod provider_messages;

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use arbitrate_llm::{
    ChatRequest, Event, GeminiProvider, Message, Provider, ProviderError, ToolCall, ToolDef,
    TurnDone,
};
use mock_http::{MockHttp, Reply};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(3);
const API_KEY: &str = "fixture&+=?#/% 密";

fn request() -> ChatRequest {
    ChatRequest {
        model: "gemini-fixture".into(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_tokens: 0,
        session_id: String::new(),
    }
}

fn message(role: &str, content: &str) -> Message {
    Message {
        role: role.into(),
        content: content.into(),
        tool_calls: Vec::new(),
        tool_call_id: String::new(),
        tool_name: String::new(),
    }
}

fn provider(server: &MockHttp) -> GeminiProvider {
    GeminiProvider::new(&format!("http://{}/gateway/", server.addr), API_KEY, false).unwrap()
}

fn sse(chunks: &[&str]) -> Reply {
    Reply::Sse {
        chunks: chunks.iter().map(|chunk| (*chunk).into()).collect(),
        delay_ms: 0,
    }
}

async fn start(
    provider: &GeminiProvider,
    request: &ChatRequest,
    cancel: watch::Receiver<bool>,
) -> Result<mpsc::Receiver<Event>, ProviderError> {
    timeout(WAIT, provider.chat_stream(request, cancel))
        .await
        .expect("stream startup timed out")
}

async fn next(events: &mut mpsc::Receiver<Event>) -> Option<Event> {
    timeout(WAIT, events.recv()).await.expect("stream stalled")
}

async fn assert_done(
    events: &mut mpsc::Receiver<Event>,
    finish_reason: &str,
    input_tokens: i64,
    output_tokens: i64,
    cached_input_tokens: i64,
) {
    let expected = TurnDone {
        finish_reason: finish_reason.into(),
        input_tokens,
        output_tokens,
        cached_input_tokens,
    };
    let event = next(events).await;
    assert!(
        matches!(&event, Some(Event::TurnDone(done)) if done == &expected),
        "{event:?}"
    );
}

const GOLDEN: &str = r#"{
  "contents": [
    {"role":"user","parts":[{"text":"资料"}]},
    {"role":"model","parts":[
      {"text":"查看"},
      {"functionCall":{"name":"read_file","args":{"path":"a"}}},
      {"functionCall":{"name":"invalid","args":{}}},
      {"functionCall":{"name":"array","args":{}}},
      {"functionCall":{"name":"null","args":{}}},
      {"functionCall":{"name":"empty","args":{}}}
    ]},
    {"role":"user","parts":[{"functionResponse":{"name":"read_file","response":{"content":"document text"}}}]},
    {"role":"model","parts":[{"text":""}]}
  ],
  "tools":[{"functionDeclarations":[
    {"name":"read_file","description":"Read a fixture","parameters":{"type":"object"}},
    {"name":"other","parameters":{"type":"object","additionalProperties":false}}
  ]}],
  "systemInstruction":{"parts":[{"text":"s1"},{"text":"s2"}]},
  "generationConfig":{"maxOutputTokens":12}
}"#;

const MIXED: &[&str] = &[
    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hel\"},",
    "{\"text\":\"ignored\",\"functionCall\":{\"name\":\"read\",\"args\":{\"path\":\"a\"}}}]}},",
    "{\"content\":{\"parts\":[{\"text\":\"\"},{\"text\":\"lo\"}]},\"finishReason\":\"STOP\"}],",
    "\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":2}}\n\n",
    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"next\"}}]},\"finishReason\":\"MAX_TOKENS\"}]}\n\n",
    "data: {\"usageMetadata\":{\"promptTokenCount\":9,\"cachedContentTokenCount\":7}}\n\n",
];

async fn assert_mixed(events: &mut tokio::sync::mpsc::Receiver<Event>) {
    assert!(matches!(next(events).await, Some(Event::TextDelta(s)) if s == "Hel"));
    match next(events).await {
        Some(Event::ToolCallDone(call)) => {
            assert_eq!(call.id, "gemini_0");
            assert_eq!(call.name, "read");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&call.arguments).unwrap(),
                serde_json::json!({"path": "a"})
            );
        }
        event => panic!("expected the read tool call, got {event:?}"),
    }
    assert!(matches!(next(events).await, Some(Event::TextDelta(s)) if s == "lo"));
    assert!(matches!(next(events).await, Some(Event::ToolCallDone(call))
        if call.id == "gemini_1" && call.name == "next" && call.arguments == "null"));
    assert_done(events, "tool_calls", 9, 0, 0).await;
    assert!(next(events).await.is_none());
}
#[tokio::test]
async fn gemini_request_matches_wire_fixture() {
    let server = MockHttp::start(vec![sse(MIXED), sse(MIXED)]);
    let provider = provider(&server);
    assert_eq!(provider.name(), "Gemini");
    let mut req = request();
    req.model = "gemini-测?#%:".into();
    req.max_tokens = 12;
    req.session_id = "fixture-session".into();

    let mut messages = provider_messages::sample_turn()
        .into_iter()
        .map(|item| Message {
            role: item.role,
            content: item.content,
            tool_calls: item
                .tool_calls
                .into_iter()
                .map(|call| ToolCall {
                    id: call.id,
                    name: call.name,
                    arguments: call.arguments,
                })
                .collect(),
            tool_call_id: item.tool_call_id,
            tool_name: item.name,
        })
        .collect::<Vec<_>>();
    messages[1].content = "查看".into();
    for (name, args) in [
        ("invalid", "{"),
        ("array", "[]"),
        ("null", "null"),
        ("empty", ""),
    ] {
        messages[1].tool_calls.push(ToolCall {
            id: "fixture-local-id".into(),
            name: name.into(),
            arguments: args.into(),
        });
    }
    messages.insert(0, message("system", "s1"));
    messages.insert(2, message("system", "s2"));
    messages.push(message("assistant", ""));
    req.messages = messages;
    req.tools = vec![
        ToolDef {
            name: "read_file".into(),
            description: "Read a fixture".into(),
            schema: json!({"type":"object"}),
        },
        ToolDef {
            name: "other".into(),
            description: String::new(),
            schema: json!({"type":"object","additionalProperties":false}),
        },
    ];
    let (_tx, rx) = watch::channel(false);
    let mut events = start(&provider, &req, rx).await.unwrap();
    assert_mixed(&mut events).await;
    let other_client =
        GeminiProvider::new(&format!("http://{}/gateway/", server.addr), API_KEY, false).unwrap();
    let (_other_tx, other_rx) = watch::channel(false);
    let mut events = start(&other_client, &req, other_rx).await.unwrap();
    assert_mixed(&mut events).await;

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].raw_body, requests[1].raw_body);
    let recorded = &requests[0];
    assert_eq!(recorded.method, "POST");
    let url = reqwest::Url::parse(&format!("http://fixture.invalid{}", recorded.path)).unwrap();
    assert_eq!(
        url.path(),
        "/gateway/v1beta/models/gemini-%E6%B5%8B%3F%23%25%3A:streamGenerateContent"
    );
    assert_eq!(
        url.query_pairs().into_owned().collect::<Vec<_>>(),
        [
            ("key".to_owned(), API_KEY.to_owned()),
            ("alt".to_owned(), "sse".to_owned())
        ]
    );
    let header = |name| {
        recorded
            .headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_slice())
    };
    assert_eq!(header("content-type"), Some(b"application/json".as_slice()));
    let agent = arbitrate_llm::transport::user_agent(
        (!cfg!(debug_assertions)).then_some(env!("CARGO_PKG_VERSION")),
    );
    assert_eq!(header("user-agent"), Some(agent.as_bytes()));
    for name in ["authorization", "x-goog-api-key", "x-opencode-session"] {
        assert_eq!(header(name), None);
    }
    assert_eq!(
        serde_json::from_slice::<Value>(&recorded.raw_body).unwrap(),
        serde_json::from_str::<Value>(GOLDEN).unwrap()
    );
}

fn release_pause(pause: &Arc<(Mutex<bool>, Condvar)>) {
    let (released, signal) = pause.as_ref();
    *released.lock().unwrap() = true;
    signal.notify_all();
}

const FIRST_TOOL: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"first\"}}]}}]}\n\n";
const SECOND_TOOL: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"second\"}}]}}]}\n\n";
const FILLER: &str =
    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"queued\"}]}}]}\n\n";

async fn assert_tool(events: &mut mpsc::Receiver<Event>, id: &str, name: &str) {
    assert!(matches!(next(events).await, Some(Event::ToolCallDone(call))
            if call.id == id && call.name == name));
}

#[tokio::test]
async fn gemini_interleaved_requests_have_independent_ids() {
    let pause = Arc::new((Mutex::new(false), Condvar::new()));
    let server = MockHttp::start(vec![
        Reply::PausedSse {
            first: format!("{FIRST_TOOL}{}{SECOND_TOOL}", FILLER.repeat(16)),
            release: Arc::clone(&pause),
        },
        sse(&[FIRST_TOOL, SECOND_TOOL]),
    ]);
    let provider = provider(&server);
    let req = request();
    let (_tx_a, rx_a) = watch::channel(false);
    let (_tx_b, rx_b) = watch::channel(false);
    let mut a = timeout(WAIT, async {
        let mut a = start(&provider, &req, rx_a).await.unwrap();
        assert_tool(&mut a, "gemini_0", "first").await;

        // A has 16 unread fillers and only 15 ordinary slots.
        let mut b = start(&provider, &req, rx_b).await.unwrap();
        assert_tool(&mut b, "gemini_0", "first").await;
        assert_tool(&mut b, "gemini_1", "second").await;
        assert_done(&mut b, "tool_calls", 0, 0, 0).await;
        assert!(next(&mut b).await.is_none());

        for _ in 0..16 {
            assert!(matches!(next(&mut a).await, Some(Event::TextDelta(text)) if text == "queued"));
        }
        assert_tool(&mut a, "gemini_1", "second").await;
        release_pause(&pause);
        a
    })
    .await
    .expect("overlapping streams did not finish the paused phase");
    assert_done(&mut a, "tool_calls", 0, 0, 0).await;
    assert!(next(&mut a).await.is_none());
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

const FIRST: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]},\"finishReason\":\"MAX_TOKENS\"}]}\n\n";

#[tokio::test]
async fn gemini_finish_reason_does_not_end_the_stream_before_eof() {
    let pause = Arc::new((Mutex::new(false), Condvar::new()));
    let server = MockHttp::start(vec![Reply::PausedSse {
        first: format!("{FIRST}{FILLER}"),
        release: Arc::clone(&pause),
    }]);
    let provider = provider(&server);
    let (_tx, rx) = watch::channel(false);
    let mut events = timeout(WAIT, async {
        let mut events = start(&provider, &request(), rx).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "a"));
        assert!(
            matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "queued")
        );
        assert!(matches!(
            events.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        release_pause(&pause);
        events
    })
    .await
    .expect("response did not reach the paused EOF");
    assert_done(&mut events, "length", 0, 0, 0).await;
    assert!(next(&mut events).await.is_none());
}

#[tokio::test]
async fn gemini_clean_eof_maps_reason_and_omits_unused_request_fields() {
    for (chunks, reason, text, max_tokens) in [
        (vec![], "stop", false, 0),
        (
            vec!["data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]}}]}\n\n"],
            "stop",
            true,
            -1,
        ),
        (
            vec!["data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\n"],
            "stop",
            false,
            0,
        ),
        (
            vec![
                FIRST,
                "data: {\"candidates\":[{\"finishReason\":\"\"}]}\n\n",
            ],
            "length",
            true,
            0,
        ),
        (
            vec!["data: {\"candidates\":[{\"finishReason\":\"SAFETY\"}]}\n\n"],
            "stop",
            false,
            0,
        ),
    ] {
        let server = MockHttp::start(vec![sse(&chunks)]);
        let provider =
            GeminiProvider::new(&format!("http://{}/gateway", server.addr), API_KEY, false)
                .unwrap();
        let mut req = request();
        req.max_tokens = max_tokens;
        let (_tx, rx) = watch::channel(false);
        let mut events = start(&provider, &req, rx).await.unwrap();
        if text {
            assert!(matches!(next(&mut events).await, Some(Event::TextDelta(s)) if s == "a"));
        }
        assert_done(&mut events, reason, 0, 0, 0).await;
        assert!(next(&mut events).await.is_none());
        let requests = server.requests.lock().unwrap();
        assert!(requests[0].path.starts_with("/gateway/v1beta/models/"));
        assert_eq!(
            serde_json::from_str::<Value>(&requests[0].body).unwrap(),
            json!({"contents":null})
        );
    }
}

#[tokio::test]
async fn gemini_invalid_sse_ends_with_decode_error() {
    for bad_frame in [
        "data: {\"candidates\":!}\n\n",
        "data: [DONE]\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"args\":[]}}]}}]}\n\n",
        "data: {\"usageMetadata\":[]}\n\n",
        "data: {\"candidates\":[[]]}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[[]]}}]}\n\n",
    ] {
        let server = MockHttp::start(vec![sse(&[FIRST, bad_frame])]);
        let provider = provider(&server);
        let (_tx, rx) = watch::channel(false);
        let mut events = start(&provider, &request(), rx).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(s)) if s == "a"));
        assert!(matches!(
            next(&mut events).await,
            Some(Event::ErrorEvent(ProviderError::Decode(_)))
        ));
        assert!(next(&mut events).await.is_none());
    }
}

#[tokio::test]
async fn gemini_ignores_null_candidate_and_part_entries() {
    let server = MockHttp::start(vec![sse(&[
        "data: null\n\n",
        "data: {\"candidates\":[null,{\"content\":{\"parts\":[null,{\"text\":\"a\"},null]}}]}\n\n",
    ])]);
    let provider = provider(&server);
    let (_tx, rx) = watch::channel(false);
    let mut events = start(&provider, &request(), rx).await.unwrap();
    assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "a"));
    assert_done(&mut events, "stop", 0, 0, 0).await;
    assert!(next(&mut events).await.is_none());
}

#[tokio::test]
async fn gemini_truncation_ends_with_transport_error() {
    let server = MockHttp::start(vec![Reply::Truncated {
        status: 200,
        prefix: FIRST.as_bytes().to_vec(),
        missing: 3,
    }]);
    let provider = provider(&server);
    let (_tx, rx) = watch::channel(false);
    let mut events = start(&provider, &request(), rx).await.unwrap();
    assert!(matches!(next(&mut events).await, Some(Event::TextDelta(s)) if s == "a"));
    match next(&mut events).await {
        Some(Event::ErrorEvent(error @ ProviderError::Transport(_))) => assert_redacted(&error),
        event => panic!("expected transport error, got {event:?}"),
    }
    assert!(next(&mut events).await.is_none());
}

#[tokio::test]
async fn gemini_cancellation_ends_stream_and_disconnects() {
    for drop_sender in [false, true] {
        let (disconnected, socket) = std::sync::mpsc::channel();
        let server = MockHttp::start(vec![Reply::SseUntilDisconnect {
            chunks: vec![FIRST.into()],
            body_sent: None,
            disconnected,
        }]);
        let provider = provider(&server);
        let (tx, rx) = watch::channel(false);
        let mut events = start(&provider, &request(), rx).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(s)) if s == "a"));
        if drop_sender {
            drop(tx);
        } else {
            tx.send(true).unwrap();
        }
        assert!(matches!(
            next(&mut events).await,
            Some(Event::ErrorEvent(ProviderError::Cancelled))
        ));
        assert!(next(&mut events).await.is_none());
        tokio::task::spawn_blocking(move || socket.recv_timeout(WAIT))
            .await
            .unwrap()
            .unwrap();
    }
}

fn assert_redacted(error: &ProviderError) {
    use std::error::Error;

    let mut fixture_url = reqwest::Url::parse("http://fixture.invalid").unwrap();
    fixture_url.query_pairs_mut().append_pair("key", API_KEY);
    let encoded_pair = fixture_url.query().unwrap();
    let mut current: Option<&dyn Error> = Some(error);
    while let Some(cause) = current {
        let rendered = format!("{cause} {cause:?}");
        assert!(!rendered.contains(API_KEY));
        assert!(!rendered.contains(encoded_pair.trim_start_matches("key=")));
        assert!(!rendered.contains(":streamGenerateContent?"));
        current = cause.source();
    }
}

#[tokio::test]
async fn gemini_sse_decode_error_redacts_reflected_query_credentials() {
    let mut fixture_url = reqwest::Url::parse("http://fixture.invalid").unwrap();
    fixture_url.query_pairs_mut().append_pair("key", API_KEY);
    let encoded_key = fixture_url.query().unwrap().strip_prefix("key=").unwrap();

    for reflected in [API_KEY, encoded_key] {
        let frame = format!(
            "data: {}\n\n",
            json!({"usageMetadata": {"promptTokenCount": reflected}})
        );
        let server = MockHttp::start(vec![sse(&[FIRST, &frame])]);
        let provider = provider(&server);
        let (_tx, rx) = watch::channel(false);
        let mut events = start(&provider, &request(), rx).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "a"));
        match next(&mut events).await {
            Some(Event::ErrorEvent(error @ ProviderError::Decode(_))) => assert_redacted(&error),
            event => panic!("expected decode error, got {event:?}"),
        }
        assert!(next(&mut events).await.is_none());
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn gemini_startup_errors_are_single_attempt_and_redacted() {
    for (reply, status) in [
        (
            Reply::Json {
                status: 403,
                body: API_KEY.into(),
            },
            Some(403),
        ),
        (
            Reply::Json {
                status: 429,
                body: API_KEY.into(),
            },
            Some(429),
        ),
        (
            Reply::Json {
                status: 503,
                body: API_KEY.into(),
            },
            Some(503),
        ),
        (Reply::Hangup, None),
    ] {
        let server = MockHttp::start(vec![reply]);
        let provider = provider(&server);
        let (_tx, rx) = watch::channel(false);
        let error = start(&provider, &request(), rx).await.unwrap_err();
        match status {
            Some(code) => {
                assert!(matches!(error, ProviderError::HttpStatus { status } if status == code))
            }
            None => assert!(matches!(error, ProviderError::Transport(_))),
        }
        assert_redacted(&error);
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn gemini_rejects_invalid_bases_and_models_before_http() {
    for base in [
        "http://fixture:fixture-secret@127.0.0.1/",
        "https://127.0.0.1/?key=fixture-secret",
        "https://127.0.0.1/#fixture-secret",
        "ftp://fixture-secret.invalid/",
    ] {
        let Err(error) = GeminiProvider::new(base, API_KEY, false) else {
            panic!("invalid base succeeded");
        };
        assert!(matches!(error, ProviderError::RequestConfig(_)));
        assert!(!format!("{error} {error:?}").contains("fixture-secret"));
    }

    let server = MockHttp::start(vec![]);
    let provider = provider(&server);
    for model in [
        "",
        " models",
        "models/gemini-fixture",
        "gemini\\fixture",
        "gemini\nfixture",
    ] {
        let mut req = request();
        req.model = model.into();
        let (_tx, rx) = watch::channel(false);
        let error = start(&provider, &req, rx).await.unwrap_err();
        assert!(
            matches!(&error, ProviderError::RequestConfig(reason) if reason == "invalid Gemini model ID")
        );
    }
    assert!(server.requests.lock().unwrap().is_empty());
}
