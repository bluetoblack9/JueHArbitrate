#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)]
#[path = "../../../tests/support/provider_messages.rs"]
mod provider_messages;

use std::sync::mpsc as sync_mpsc;
use std::time::Duration;

use arbitrate_llm::{
    AnthropicProvider, ChatRequest, Event, Message, Provider, ProviderError, ToolCall, ToolDef,
    TurnDone,
};
use mock_http::{MockHttp, Reply};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(3);
const KEY: &str = "synthetic-anthropic";
const TEXT: &str = "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"first\"}}\n\n";
const STOP: &str = "data: {\"type\":\"message_stop\"}\n\n";

fn request() -> ChatRequest {
    ChatRequest {
        model: "fixture-model".into(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_tokens: 256,
        session_id: "not-for-anthropic".into(),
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

fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: arguments.into(),
    }
}

fn tool_result(id: &str, content: &str) -> Message {
    Message {
        tool_call_id: id.into(),
        tool_name: "ignored".into(),
        ..message("tool", content)
    }
}

fn provider(server: &MockHttp) -> AnthropicProvider {
    AnthropicProvider::new(&format!("http://{}/gateway", server.addr), KEY, false).unwrap()
}

fn sse(chunks: &[&str]) -> Reply {
    Reply::Sse {
        chunks: chunks.iter().map(|chunk| (*chunk).into()).collect(),
        delay_ms: 0,
    }
}

async fn open(
    provider: &AnthropicProvider,
    request: &ChatRequest,
    cancel: watch::Receiver<bool>,
) -> Result<mpsc::Receiver<Event>, ProviderError> {
    timeout(WAIT, provider.chat_stream(request, cancel))
        .await
        .expect("stream startup took too long")
}

async fn next(events: &mut mpsc::Receiver<Event>) -> Option<Event> {
    timeout(WAIT, events.recv())
        .await
        .expect("stream did not yield or close")
}

async fn assert_done(
    events: &mut mpsc::Receiver<Event>,
    finish_reason: &str,
    input_tokens: i64,
    output_tokens: i64,
) {
    let expected = TurnDone {
        finish_reason: finish_reason.into(),
        input_tokens,
        output_tokens,
        cached_input_tokens: 0,
    };
    assert!(matches!(next(events).await, Some(Event::TurnDone(done)) if done == expected));
    assert!(next(events).await.is_none());
}

#[tokio::test]
async fn anthropic_request_wire() {
    let server = MockHttp::start(vec![sse(&[STOP])]);
    let provider = provider(&server);
    assert_eq!(provider.name(), "Anthropic");

    // M2 owns the domain-to-request projection. Exercise its applicable fields here.
    let mut shared = provider_messages::sample_turn()
        .into_iter()
        .map(|source| Message {
            tool_call_id: source.tool_call_id,
            tool_name: source.name,
            tool_calls: source
                .tool_calls
                .into_iter()
                .map(|t| call(&t.id, &t.name, &t.arguments))
                .collect(),
            ..message(&source.role, &source.content)
        });
    let user = shared.next().unwrap();
    let mut assistant = shared.next().unwrap();
    assistant.content = "checking".into();
    assistant.tool_calls.push(call("b", "read_file", ""));
    let result = shared.next().unwrap();

    let mut request = request();
    request.messages = vec![
        message("system", "policy"),
        user,
        message("assistant", "plain"),
        assistant,
        result,
        tool_result("b", ""),
        message("user", "followup"),
        tool_result("call-1", "again"),
        message("system", "later"),
    ];
    request.tools.push(ToolDef {
        name: "read_file".into(),
        description: "Find".into(),
        schema: json!({"type": "object"}),
    });
    let (_cancel, watcher) = watch::channel(false);
    let mut events = open(&provider, &request, watcher).await.unwrap();
    assert_done(&mut events, "", 0, 0).await;

    let recorded = server.requests.lock().unwrap();
    let [sent] = recorded.as_slice() else {
        panic!("expected one request, got {}", recorded.len());
    };
    assert_eq!(sent.method, "POST");
    assert_eq!(sent.path, "/gateway/v1/messages");
    let header = |name: &str| {
        sent.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_slice())
    };
    assert_eq!(header("x-api-key"), Some(KEY.as_bytes()));
    assert_eq!(header("anthropic-version"), Some(b"2023-06-01".as_slice()));
    assert_eq!(header("content-type"), Some(b"application/json".as_slice()));
    assert_eq!(header("accept"), Some(b"text/event-stream".as_slice()));
    assert!(header("user-agent").unwrap().starts_with(b"arbitrate/"));
    assert_eq!(header("authorization"), None);
    assert_eq!(header("x-opencode-session"), None);
    let body: Value = serde_json::from_str(&sent.body).unwrap();
    assert_eq!(
        body,
        json!({
            "model": "fixture-model", "max_tokens": 256, "system": "policy",
            "messages": [
                {"role":"user","content":"资料"},
                {"role":"assistant","content":"plain"},
                {"role":"assistant","content":[
                    {"type":"text","text":"checking"},
                    {"type":"tool_use","id":"call-1","name":"read_file","input":{"path":"a"}},
                    {"type":"tool_use","id":"b","name":"read_file","input":{}}
                ]},
                {"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"call-1","content":"document text"},
                    {"type":"tool_result","tool_use_id":"b"}
                ]},
                {"role":"user","content":"followup"},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"call-1","content":"again"}]},
                {"role":"system","content":"later"}
            ],
            "tools": [{"name":"read_file","description":"Find","input_schema":{"type":"object"}}],
            "stream": true
        })
    );
}

#[tokio::test]
async fn anthropic_optional_fields() {
    let server = MockHttp::start(vec![sse(&[STOP]); 3]);
    let provider = provider(&server);
    let mut request = request();
    request.messages.push(message("system", ""));
    let mut assistant = message("assistant", "");
    assistant.tool_calls.push(call("a", "lookup", ""));
    request.messages.push(assistant);
    let (_cancel, watcher) = watch::channel(false);
    for _ in 0..2 {
        let mut events = open(&provider, &request, watcher.clone()).await.unwrap();
        assert_done(&mut events, "", 0, 0).await;
    }
    request.messages.pop();
    let mut events = open(&provider, &request, watcher).await.unwrap();
    assert_done(&mut events, "", 0, 0).await;

    let records = server.requests.lock().unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0].raw_body, records[1].raw_body);
    assert_eq!(
        serde_json::from_str::<Value>(&records[0].body).unwrap(),
        json!({
            "model": "fixture-model",
            "messages": [{"role":"assistant","content":[{"type":"tool_use","id":"a","name":"lookup","input":{}}]}],
            "max_tokens": 256, "stream": true
        })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&records[2].body).unwrap(),
        json!({
            "model":"fixture-model", "messages": [], "max_tokens": 256, "stream": true
        })
    );
}

#[tokio::test]
async fn anthropic_preserves_tool_input_numbers_and_request_bytes() {
    const ARGUMENTS: &str = r#"{"limit":18446744073709551617,"amount":0.1234567890123456789}"#;
    let server = MockHttp::start(vec![sse(&[STOP]); 2]);
    let mut request = request();
    let mut assistant = message("assistant", "");
    assistant.tool_calls.push(call("a", "lookup", ARGUMENTS));
    request.messages.push(assistant);
    let (_cancel, watcher) = watch::channel(false);

    for _ in 0..2 {
        let adapter = provider(&server);
        let mut events = open(&adapter, &request, watcher.clone()).await.unwrap();
        assert_done(&mut events, "", 0, 0).await;
    }

    let records = server.requests.lock().unwrap();
    assert_eq!(records.len(), 2);
    assert!(records[0].body.contains(&format!("\"input\":{ARGUMENTS}")));
    assert_eq!(records[0].raw_body, records[1].raw_body);
}

#[tokio::test]
async fn anthropic_startup_errors() {
    let server = MockHttp::start(vec![]);
    let adapter = provider(&server);
    let mut request = request();
    let (_cancel, watcher) = watch::channel(false);
    for max_tokens in [0, -1] {
        request.max_tokens = max_tokens;
        assert!(matches!(
            open(&adapter, &request, watcher.clone()).await,
            Err(ProviderError::RequestConfig(_))
        ));
    }
    request.max_tokens = 256;
    let mut assistant = message("assistant", "");
    assistant.tool_calls.push(call("a", "lookup", "{bad"));
    request.messages.push(assistant);
    assert!(matches!(
        open(&adapter, &request, watcher.clone()).await,
        Err(ProviderError::Encode(_))
    ));
    assert!(server.requests.lock().unwrap().is_empty());
    request.messages.clear();

    for status in [429, 503] {
        let server = MockHttp::start(vec![
            Reply::Json {
                status,
                body: "synthetic-error-body".into(),
            },
            sse(&[STOP]),
        ]);
        let error = open(&provider(&server), &request, watcher.clone())
            .await
            .unwrap_err();
        assert!(matches!(error, ProviderError::HttpStatus { status: actual } if actual == status));
        let rendered = format!("{error} {error:?}");
        assert!(!rendered.contains(KEY));
        assert!(!rendered.contains("synthetic-error-body"));
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}

const FRAMES: &str = r#"{"type":"message_start","message":{"usage":{"input_tokens":17,"output_tokens":2,"cache_read_input_tokens":13}}}
{"type":"ping"}
{"type":"content_block_start","index":0,"content_block":{"type":"text","text":"ignored start text"}}
{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"查找"}}
{"type":"content_block_start","index":7,"content_block":{"type":"tool_use","id":"a","name":"lookup","input":{}}}
{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"b","name":"lookup","input":{}}}
{"type":"content_block_delta","index":7,"delta":{"type":"input_json_delta","partial_json":"{\"q\":"}}
{"type":"content_block_delta","index":99,"delta":{"type":"input_json_delta","partial_json":"ignored"}}
{"type":"content_block_stop","index":2}
{"type":"content_block_stop","index":2}
{"type":"content_block_delta","index":7,"delta":{"type":"input_json_delta","partial_json":"\"rust\"}"}}
{"type":"content_block_stop","index":7}
{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}
{"type":"message_delta","delta":{"stop_reason":""},"usage":{"output_tokens":9,"input_tokens":"ignored by message_delta"}}"#;

#[tokio::test]
async fn anthropic_stream_orders_events() {
    let mut chunks = vec![": keepalive\r\n\r\nevent: message_start\r\ndata: {\"type\":".into()];
    let mut lines = FRAMES.lines();
    chunks.push(format!(
        "{}\r\n\r\n",
        lines.next().unwrap().split_once(':').unwrap().1
    ));
    chunks.extend(lines.map(|line| format!("data: {line}\n\n")));
    chunks.push(STOP.into());
    let (disconnected_tx, disconnected_rx) = sync_mpsc::channel();
    let mut with_tail = chunks.clone();
    with_tail.push(TEXT.into());
    let mut scripts = vec![
        Reply::Sse {
            chunks: with_tail,
            delay_ms: 0,
        },
        Reply::SseUntilDisconnect {
            chunks,
            body_sent: None,
            disconnected: disconnected_tx,
        },
    ];
    let start = format!("data: {}\n\n", FRAMES.lines().next().unwrap());
    for reason in ["", "end_turn", "max_tokens"] {
        let delta = format!(
            "data: {}\n\n",
            json!({"type": "message_delta", "delta": {"stop_reason": reason}})
        );
        scripts.push(sse(&[&start, &delta, STOP]));
    }
    let server = MockHttp::start(scripts);
    let provider = provider(&server);
    let request = request();
    let (_cancel, watcher) = watch::channel(false);

    for _ in 0..2 {
        let mut events = open(&provider, &request, watcher.clone()).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "查找"));
        assert!(
            matches!(next(&mut events).await, Some(Event::ToolCallDone(tool)) if tool == call("b", "lookup", ""))
        );
        assert!(
            matches!(next(&mut events).await, Some(Event::ToolCallDone(tool)) if tool == call("a", "lookup", r#"{"q":"rust"}"#))
        );
        assert_done(&mut events, "tool_use", 17, 9).await;
    }
    tokio::task::spawn_blocking(move || disconnected_rx.recv_timeout(WAIT))
        .await
        .unwrap()
        .unwrap();
    for reason in ["", "end_turn", "max_tokens"] {
        let mut events = open(&provider, &request, watcher.clone()).await.unwrap();
        assert_done(&mut events, reason, 17, 2).await;
    }
}

#[tokio::test]
async fn anthropic_clean_eof_is_silent() {
    let inflight = concat!(
        "data: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"tool_use\",\"id\":\"pending\",\"name\":\"lookup\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\"}}\n\n",
    );
    let server = MockHttp::start(vec![sse(&[TEXT, inflight]), sse(&[])]);
    let provider = provider(&server);
    let request = request();
    let (_cancel, watcher) = watch::channel(false);
    let mut events = open(&provider, &request, watcher.clone()).await.unwrap();
    assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "first"));
    assert!(next(&mut events).await.is_none());
    let mut events = open(&provider, &request, watcher).await.unwrap();
    assert!(next(&mut events).await.is_none());
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn anthropic_stream_error_is_terminal() {
    let server = MockHttp::start(vec![
        sse(&[TEXT, "data: {broken\n\n"]),
        sse(&[TEXT, "data: [DONE]\n\n"]),
        Reply::Truncated {
            status: 200,
            prefix: TEXT.as_bytes().to_vec(),
            missing: 8,
        },
    ]);
    let provider = provider(&server);
    let request = request();
    let (_cancel, watcher) = watch::channel(false);
    for transport_error in [false, false, true] {
        let mut events = open(&provider, &request, watcher.clone()).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "first"));
        let event = next(&mut events).await;
        if transport_error {
            assert!(matches!(
                event,
                Some(Event::ErrorEvent(ProviderError::Transport(_)))
            ));
        } else {
            assert!(matches!(
                event,
                Some(Event::ErrorEvent(ProviderError::Decode(_)))
            ));
        }
        assert!(next(&mut events).await.is_none());
    }
    assert_eq!(server.requests.lock().unwrap().len(), 3);
}

fn assert_redacted(error: &ProviderError) {
    use std::error::Error;

    let mut current: Option<&dyn Error> = Some(error);
    while let Some(cause) = current {
        let rendered = format!("{cause} {cause:?}");
        assert!(!rendered.contains(KEY), "{rendered}");
        current = cause.source();
    }
}

#[tokio::test]
async fn anthropic_error_event_is_terminal_and_redacted() {
    let error_frame = format!(
        "event: error\ndata: {}\n\n",
        json!({"type": "error", "error": {"type": "overloaded_error", "message": KEY}})
    );
    let (disconnected_tx, disconnected_rx) = sync_mpsc::channel();
    let server = MockHttp::start(vec![
        sse(&[TEXT, &error_frame]),
        Reply::SseUntilDisconnect {
            chunks: vec![TEXT.into(), error_frame, TEXT.into()],
            body_sent: None,
            disconnected: disconnected_tx,
        },
    ]);
    let provider = provider(&server);
    let request = request();
    let (_cancel, watcher) = watch::channel(false);

    for _ in 0..2 {
        let mut events = open(&provider, &request, watcher.clone()).await.unwrap();
        assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "first"));
        match next(&mut events).await {
            Some(Event::ErrorEvent(error @ ProviderError::InvalidStream(_))) => {
                assert_redacted(&error)
            }
            event => panic!("expected invalid stream error event, got {event:?}"),
        }
        assert!(next(&mut events).await.is_none());
    }
    tokio::task::spawn_blocking(move || disconnected_rx.recv_timeout(WAIT))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn anthropic_decode_error_redacts_reflected_credentials() {
    let frame = format!(
        "data: {}\n\n",
        json!({"type": "message_start", "message": {"usage": {"input_tokens": KEY}}})
    );
    let server = MockHttp::start(vec![sse(&[TEXT, &frame])]);
    let provider = provider(&server);
    let request = request();
    let (_cancel, watcher) = watch::channel(false);

    let mut events = open(&provider, &request, watcher).await.unwrap();
    assert!(matches!(next(&mut events).await, Some(Event::TextDelta(text)) if text == "first"));
    match next(&mut events).await {
        Some(Event::ErrorEvent(error @ ProviderError::Decode(_))) => assert_redacted(&error),
        event => panic!("expected decode error event, got {event:?}"),
    }
    assert!(next(&mut events).await.is_none());
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}
