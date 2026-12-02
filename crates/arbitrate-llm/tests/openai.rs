#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;
#[allow(dead_code)]
#[path = "../../../tests/support/provider_messages.rs"]
mod provider_messages;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex, mpsc as sync_mpsc};
use std::time::Duration;

use arbitrate_llm::transport::TransportClient;
use arbitrate_llm::{
    ChatRequest, Event, Message, OpenAiProvider, Provider, ProviderError, ToolCall, ToolDef,
    TurnDone,
};
use mock_http::{MockHttp, Reply};
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};

const TARGET: &str = "/gateway/custom?api-version=fixture";
const API_KEY: &str = "synthetic-bearer";
const WAIT: Duration = Duration::from_secs(2);
const FIRST: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n";
const TAIL: &str = r#"data: {"choices":[{"delta":{"content":"tail"}}]}"#;
const GOLDEN: &[u8] = br#"{"model":"fixture-model","messages":[{"role":"system","content":"policy"},{"role":"user","content":"question"},{"role":"assistant","content":"plain answer"},{"role":"assistant","content":null,"tool_calls":[{"id":"call-1","type":"function","function":{"name":"lookup","arguments":"{\"q\":\"x\"}"}}]},{"role":"tool","content":"result","tool_call_id":"call-1","name":"lookup"}],"tools":[{"type":"function","function":{"name":"lookup","description":"Fixture tool","parameters":{"properties":{"q":{"type":"string"}},"type":"object"}}}],"stream":true,"stream_options":{"include_usage":true}}"#;

fn request() -> ChatRequest {
    ChatRequest {
        model: "fixture-model".into(),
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

fn tool_call(id: &str, name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: arguments.into(),
    }
}

fn provider(server: &MockHttp) -> OpenAiProvider {
    timed_provider(server, TARGET, Duration::from_secs(10))
}

fn timed_provider(server: &MockHttp, path: &str, duration: Duration) -> OpenAiProvider {
    OpenAiProvider::with_options(
        API_KEY.into(),
        Url::parse(&format!("http://{}{path}", server.addr)).unwrap(),
        TransportClient::new(HeaderMap::new(), false).unwrap(),
        duration,
    )
    .unwrap()
}

fn sse(chunks: &[&str]) -> Reply {
    Reply::Sse {
        chunks: chunks.iter().map(|chunk| (*chunk).into()).collect(),
        delay_ms: 0,
    }
}

fn done() -> Reply {
    sse(&["data: [DONE]\n\n"])
}

async fn open(
    provider: &OpenAiProvider,
    request: &ChatRequest,
    cancel: watch::Receiver<bool>,
) -> mpsc::Receiver<Event> {
    timeout(WAIT, provider.chat_stream(request, cancel))
        .await
        .expect("stream startup took too long")
        .expect("stream startup failed")
}

async fn next(events: &mut mpsc::Receiver<Event>) -> Option<Event> {
    timeout(WAIT, events.recv())
        .await
        .expect("stream did not yield or close")
}

async fn assert_text(events: &mut mpsc::Receiver<Event>, expected: &str) {
    let event = next(events).await;
    assert!(
        matches!(&event, Some(Event::TextDelta(text)) if text == expected),
        "expected text {expected:?}, got {event:?}"
    );
}

async fn assert_done(
    events: &mut mpsc::Receiver<Event>,
    finish_reason: &str,
    input_tokens: i64,
    output_tokens: i64,
    cached_input_tokens: i64,
) {
    let event = next(events).await;
    let expected = TurnDone {
        finish_reason: finish_reason.into(),
        input_tokens,
        output_tokens,
        cached_input_tokens,
    };
    assert!(
        matches!(&event, Some(Event::TurnDone(actual)) if actual == &expected),
        "expected {expected:?}, got {event:?}"
    );
    assert!(next(events).await.is_none());
}

#[tokio::test]
async fn request_wire_and_session_headers() {
    let server = MockHttp::start(vec![done(); 4]);
    let mut defaults = HeaderMap::new();
    defaults.insert("x-opencode-session", HeaderValue::from_static("inherited"));
    defaults.insert("x-fixture-default", HeaderValue::from_static("kept"));
    let provider = OpenAiProvider::with_options(
        API_KEY.into(),
        Url::parse(&format!("http://{}{TARGET}", server.addr)).unwrap(),
        TransportClient::new(defaults, false).unwrap(),
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(provider.name(), "OpenAI");
    let mut request = request();
    request.messages = vec![
        message("system", "policy"),
        Message {
            tool_calls: vec![tool_call("sentinel", "ignored", "{}")],
            ..message("user", "question")
        },
        message("assistant", "plain answer"),
        Message {
            tool_calls: vec![tool_call("call-1", "lookup", r#"{"q":"x"}"#)],
            ..message("assistant", "ignored text")
        },
        Message {
            tool_call_id: "call-1".into(),
            tool_name: "lookup".into(),
            ..message("tool", "result")
        },
    ];
    request.tools = vec![ToolDef {
        name: "lookup".into(),
        description: "Fixture tool".into(),
        schema: json!({"type": "object", "properties": {"q": {"type": "string"}}}),
    }];
    let (_sender, cancel) = watch::channel(false);
    for session in ["", "session-fixture", "session-fixture"] {
        request.session_id = session.into();
        assert_done(
            &mut open(&provider, &request, cancel.clone()).await,
            "",
            0,
            0,
            0,
        )
        .await;
    }
    request.messages.clear();
    request.tools.clear();
    request.max_tokens = 25;
    assert_done(&mut open(&provider, &request, cancel).await, "", 0, 0, 0).await;

    let recorded = server.requests.lock().unwrap();
    assert_eq!(recorded.len(), 4);
    let expected_agent = if cfg!(debug_assertions) {
        "arbitrate/dev"
    } else {
        "arbitrate/0.1.0"
    };
    for (index, entry) in recorded.iter().enumerate() {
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
        assert_eq!(values("authorization"), [b"Bearer synthetic-bearer"]);
        assert_eq!(values("content-type"), [b"application/json"]);
        assert_eq!(values("user-agent"), [expected_agent.as_bytes()]);
        assert_eq!(values("x-fixture-default"), [b"kept"]);
        if index == 0 {
            assert!(values("x-opencode-session").is_empty());
        } else {
            assert_eq!(values("x-opencode-session"), [b"session-fixture"]);
        }
        let expected: &[u8] = if index < 3 {
            GOLDEN
        } else {
            br#"{"model":"fixture-model","messages":[],"max_tokens":25,"stream":true,"stream_options":{"include_usage":true}}"#
        };
        assert_eq!(entry.raw_body, expected, "request {index}: {}", entry.body);
        assert_eq!(
            serde_json::from_slice::<Value>(&entry.raw_body).unwrap(),
            serde_json::from_slice::<Value>(expected).unwrap()
        );
    }
}

#[tokio::test]
async fn projected_messages_preserve_tool_association_without_extra_fields() {
    let history = provider_messages::sample_turn();
    let original_history = history.clone();
    let notes = "\n\n[image: 2 张图片未透传 — 当前 provider 不支持图片输入]\n\n[file: 1 个文档未透传 — 当前 provider 不支持文件输入]";
    let mut request = request();
    request.messages = vec![
        message("user", &format!("{}{notes}", history[0].content)),
        Message {
            tool_calls: history[1]
                .tool_calls
                .iter()
                .map(|call| tool_call(&call.id, &call.name, &call.arguments))
                .collect(),
            ..message("assistant", &history[1].content)
        },
        Message {
            tool_call_id: history[2].tool_call_id.clone(),
            tool_name: history[2].name.clone(),
            ..message("tool", &history[2].content)
        },
    ];
    let original_request = request.clone();
    let server = MockHttp::start(vec![done()]);
    let (_sender, cancel) = watch::channel(false);
    assert_done(
        &mut open(&provider(&server), &request, cancel).await,
        "",
        0,
        0,
        0,
    )
    .await;
    let recorded = server.requests.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let body: Value = serde_json::from_slice(&recorded[0].raw_body).unwrap();
    // Exact object equality also excludes attachment and assistant metadata fields.
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": "资料\n\n[image: 2 张图片未透传 — 当前 provider 不支持图片输入]\n\n[file: 1 个文档未透传 — 当前 provider 不支持文件输入]"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "call-1", "type": "function", "function": {"name": "read_file", "arguments": r#"{"path":"a"}"#}}
            ]},
            {"role": "tool", "content": "document text", "name": "read_file", "tool_call_id": "call-1"}
        ])
    );
    assert_eq!(history, original_history);
    assert_eq!(request, original_request);
}

#[test]
fn rejects_unsupported_and_sensitive_endpoints() {
    for endpoint in [
        "foo://example.invalid/chat?key=query-fixture",
        "https://user-fixture:password-fixture@example.invalid/chat?key=query-fixture",
        "https://example.invalid/chat?key=query-fixture#fragment-fixture",
    ] {
        let result = OpenAiProvider::with_options(
            API_KEY.into(),
            Url::parse(endpoint).unwrap(),
            TransportClient::new(HeaderMap::new(), false).unwrap(),
            WAIT,
        );
        let error = result.err().expect("invalid endpoint was accepted");
        assert!(
            matches!(error, ProviderError::RequestConfig(_)),
            "{error:?}"
        );
        for secret in [
            API_KEY,
            "user-fixture",
            "password-fixture",
            "query-fixture",
            "fragment-fixture",
        ] {
            assert!(!error.to_string().contains(secret), "{error}");
        }
    }
}

#[tokio::test]
async fn assembles_text_ordered_tools_and_latest_usage() {
    let server = MockHttp::start(vec![sse(&[
        ": heartbeat\r\ndata:\n\nevent: ignored\r\ndata: {\"cho",
        concat!(
            r#"ices":[{"delta":{"content":"甲","tool_calls":[{"index":1,"id":"call-2","function":{"name":"second","arguments":"{}"}},{"index":0,"id":"old","function":{"name":"old","arguments":"{\"q\":"}},{"index":3,"id":"gap"}]}}]}"#,
            "\r\n\n",
            r#"data: {"choices":[{"delta":{"content":"乙","tool_calls":[{"index":0,"id":"call-1","function":{"name":"lookup","arguments":"1}"}}]},"finish_reason":"length"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"","function":{"name":"","arguments":""}}]},"finish_reason":""},{"delta":{},"finish_reason":null}],"usage":{"prompt_tokens":10,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":4}}}"#,
            "\r\n\n",
        ),
        "data: [DONE]\n\n",
    ])]);
    let (_sender, cancel) = watch::channel(false);
    let mut events = open(&provider(&server), &request(), cancel).await;
    assert_text(&mut events, "甲").await;
    assert_text(&mut events, "乙").await;
    for expected in [
        tool_call("call-1", "lookup", r#"{"q":1}"#),
        tool_call("call-2", "second", "{}"),
    ] {
        let event = next(&mut events).await;
        assert!(
            matches!(&event, Some(Event::ToolCallDone(call)) if call == &expected),
            "{event:?}"
        );
    }
    assert_done(&mut events, "length", 10, 3, 4).await;
}

#[tokio::test]
async fn usage_without_cache_details_resets_prior_cached_tokens() {
    let server = MockHttp::start(vec![sse(&[concat!(
        r#"data: {"usage":{"prompt_tokens":10,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":4}}}"#,
        "\n\n",
        r#"data: {"usage":{"prompt_tokens":11,"completion_tokens":5}}"#,
        "\n\n",
    )])]);
    let (_sender, cancel) = watch::channel(false);
    let mut events = open(&provider(&server), &request(), cancel).await;
    assert_done(&mut events, "", 11, 5, 0).await;
}

#[tokio::test]
async fn refuses_http_errors_without_resending_or_echoing_body() {
    for status in [429, 503] {
        let server = MockHttp::start(vec![
            Reply::Json {
                status,
                body: format!(r#"{{"message":"{API_KEY}"}}"#),
            },
            done(),
        ]);
        let (_sender, cancel) = watch::channel(false);
        let error = timeout(WAIT, provider(&server).chat_stream(&request(), cancel))
            .await
            .unwrap()
            .unwrap_err();
        assert!(matches!(error, ProviderError::HttpStatus { status: actual } if actual == status));
        assert_eq!(
            error.to_string(),
            format!("provider returned HTTP status {status}")
        );
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn does_not_follow_redirect() {
    let target = MockHttp::start(vec![done()]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse(&format!(
        "http://{}/redirect",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let location = format!("http://{}/unexpected", target.addr);
    let response = tokio::task::spawn_blocking(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + WAIT;
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "no request to redirect fixture"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("redirect fixture accept failed: {error}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(WAIT)).unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut content_length = 0;
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.strip_prefix("content-length:") {
                content_length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; content_length];
        reader.read_exact(&mut body).unwrap();
        write!(socket, "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let provider = OpenAiProvider::with_options(
        API_KEY.into(),
        url,
        TransportClient::new(HeaderMap::new(), false).unwrap(),
        WAIT,
    )
    .unwrap();
    let (_sender, cancel) = watch::channel(false);
    let error = timeout(WAIT, provider.chat_stream(&request(), cancel))
        .await
        .unwrap()
        .unwrap_err();
    response.await.unwrap();
    assert!(
        matches!(error, ProviderError::HttpStatus { status: 307 }),
        "{error:?}"
    );
    assert!(target.requests.lock().unwrap().is_empty());
}

fn paused_headers() -> (MockHttp, Arc<(Mutex<bool>, Condvar)>) {
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let server = MockHttp::start(vec![Reply::PausedHeaders {
        release: release.clone(),
    }]);
    (server, release)
}

fn release_headers((released, signal): &(Mutex<bool>, Condvar)) {
    *released.lock().unwrap() = true;
    signal.notify_all();
}

#[tokio::test]
async fn timeout_waiting_for_headers_redacts_url() {
    let (server, release) = paused_headers();
    let provider = timed_provider(
        &server,
        "/headers?fixture_key=synthetic-secret",
        Duration::from_secs(1),
    );
    let (_sender, cancel) = watch::channel(false);
    let result = timeout(
        Duration::from_secs(3),
        provider.chat_stream(&request(), cancel),
    )
    .await;
    release_headers(&release);
    let error = result.expect("provider timeout did not fire").unwrap_err();
    assert!(
        matches!(&error, ProviderError::Transport(err) if err.is_timeout() && err.url().is_none()),
        "{error:?}"
    );
    assert!(!error.to_string().contains("synthetic-secret"));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn cancelling_while_waiting_for_headers_returns_startup_error() {
    let (server, release) = paused_headers();
    let provider = provider(&server);
    let request = request();
    let (sender, cancel) = watch::channel(false);
    let operation = provider.chat_stream(&request, cancel);
    tokio::pin!(operation);
    let wait_for_request = async {
        while server.requests.lock().unwrap().is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        result = &mut operation => panic!("request finished before cancellation: {result:?}"),
        result = timeout(WAIT, wait_for_request) => result.unwrap(),
    }
    sender.send_replace(true);
    let result = timeout(WAIT, operation).await;
    release_headers(&release);
    assert!(matches!(result.unwrap(), Err(ProviderError::Cancelled)));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn pre_cancelled_and_closed_signals_skip_http_request() {
    let server = MockHttp::start(vec![done()]);
    let provider = provider(&server);
    let (cancelled, pre_cancelled) = watch::channel(true);
    let (closed, sender_closed) = watch::channel(false);
    drop(closed);
    for signal in [pre_cancelled, sender_closed] {
        let result = timeout(WAIT, provider.chat_stream(&request(), signal))
            .await
            .unwrap();
        assert!(
            matches!(result, Err(ProviderError::Cancelled)),
            "{result:?}"
        );
    }
    drop(cancelled);
    assert!(server.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn clean_eof_parses_unterminated_data_line() {
    let server = MockHttp::start(vec![Reply::Bytes {
        content_type: "text/event-stream".into(),
        body: format!("{FIRST}{TAIL}").into_bytes(),
    }]);
    let (_sender, cancel) = watch::channel(false);
    let mut events = open(&provider(&server), &request(), cancel).await;
    assert_text(&mut events, "first").await;
    assert_text(&mut events, "tail").await;
    assert_done(&mut events, "", 0, 0, 0).await;
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn truncated_body_discards_unterminated_data_line() {
    let server = MockHttp::start(vec![Reply::Truncated {
        status: 200,
        prefix: format!("{FIRST}{TAIL}").into_bytes(),
        missing: 16,
    }]);
    let (_sender, cancel) = watch::channel(false);
    let mut events = open(&provider(&server), &request(), cancel).await;
    assert_text(&mut events, "first").await;
    let event = next(&mut events).await;
    assert!(
        matches!(event, Some(Event::ErrorEvent(ProviderError::Transport(err))) if err.url().is_none())
    );
    assert!(next(&mut events).await.is_none());
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn malformed_json_and_nonobject_frames_end_with_decode_error() {
    for invalid in [
        "{malformed",
        "[]",
        r#"{"choices":[[]]}"#,
        r#"{"choices":[null]}"#,
    ] {
        let chunk = format!("{FIRST}data: {invalid}\n\n{FIRST}");
        let server = MockHttp::start(vec![sse(&[&chunk])]);
        let (_sender, cancel) = watch::channel(false);
        let mut events = open(&provider(&server), &request(), cancel).await;
        assert_text(&mut events, "first").await;
        let event = next(&mut events).await;
        assert!(
            matches!(event, Some(Event::ErrorEvent(ProviderError::Decode(_)))),
            "{event:?}"
        );
        assert!(next(&mut events).await.is_none());
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn null_payload_and_unicode_whitespace_are_accepted() {
    let server = MockHttp::start(vec![sse(&[concat!(
        "data: null\r\n",
        "data:\u{2003}",
        r#"{"choices":[{"delta":{"content":"甲"}}]}"#,
        "\u{3000}\r\n",
        "data: [DONE]\n",
    )])]);
    let (_sender, cancel) = watch::channel(false);
    let mut events = open(&provider(&server), &request(), cancel).await;
    assert_text(&mut events, "甲").await;
    assert_done(&mut events, "", 0, 0, 0).await;
}

fn held_body(chunk: String) -> (MockHttp, sync_mpsc::Receiver<()>, sync_mpsc::Receiver<()>) {
    let (body_sent, sent) = sync_mpsc::channel();
    let (disconnected, closed) = sync_mpsc::channel();
    let server = MockHttp::start(vec![Reply::SseUntilDisconnect {
        chunks: vec![chunk],
        body_sent: Some(body_sent),
        disconnected,
    }]);
    (server, sent, closed)
}

async fn wait_for_signal(signal: sync_mpsc::Receiver<()>) {
    tokio::task::spawn_blocking(move || signal.recv_timeout(WAIT))
        .await
        .expect("signal waiter task failed")
        .expect("fixture did not send the expected signal");
}

#[tokio::test]
async fn done_closes_connection_and_ignores_later_data_in_same_chunk() {
    let (server, sent, disconnected) =
        held_body(format!("{FIRST}data: [DONE]\n\ndata: {{malformed\n\n"));
    let (_sender, cancel) = watch::channel(false);
    let mut events = open(&provider(&server), &request(), cancel).await;
    wait_for_signal(sent).await;
    assert_text(&mut events, "first").await;
    assert_done(&mut events, "", 0, 0, 0).await;
    wait_for_signal(disconnected).await;
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn request_timeout_covers_body_reads_after_first_event() {
    let (server, sent, disconnected) = held_body(FIRST.into());
    let provider = timed_provider(&server, TARGET, Duration::from_secs(1));
    let (_sender, cancel) = watch::channel(false);
    timeout(Duration::from_secs(3), async {
        let mut events = open(&provider, &request(), cancel).await;
        wait_for_signal(sent).await;
        assert_text(&mut events, "first").await;
        let event = next(&mut events).await;
        assert!(matches!(event, Some(Event::ErrorEvent(ProviderError::Transport(err))) if err.is_timeout() && err.url().is_none()));
        assert!(next(&mut events).await.is_none());
        wait_for_signal(disconnected).await;
    }).await.expect("body timeout did not fire");
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

async fn assert_cancelled(events: &mut mpsc::Receiver<Event>) {
    let event = next(events).await;
    assert!(
        matches!(event, Some(Event::ErrorEvent(ProviderError::Cancelled))),
        "{event:?}"
    );
    assert!(next(events).await.is_none());
}

#[tokio::test]
async fn cancellation_and_closed_watch_end_open_stream() {
    for close_sender in [false, true] {
        let (server, sent, disconnected) = held_body(FIRST.into());
        let (sender, cancel) = watch::channel(false);
        let mut events = open(&provider(&server), &request(), cancel).await;
        wait_for_signal(sent).await;
        assert_text(&mut events, "first").await;

        if close_sender {
            drop(sender);
        } else {
            sender.send_replace(true);
        }
        assert_cancelled(&mut events).await;
        wait_for_signal(disconnected).await;
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn dropping_receiver_disconnects_during_body_read() {
    let (server, sent, disconnected) = held_body(FIRST.into());
    let (_sender, cancel) = watch::channel(false);
    let mut events = open(&provider(&server), &request(), cancel).await;
    wait_for_signal(sent).await;
    assert_text(&mut events, "first").await;
    drop(events);
    wait_for_signal(disconnected).await;
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

fn numbered_events() -> String {
    let mut chunk = String::new();
    for index in 0..32 {
        use std::fmt::Write as _;
        writeln!(
            chunk,
            r#"data: {{"choices":[{{"delta":{{"content":"{index}"}}}}]}}"#
        )
        .unwrap();
    }
    chunk
}

async fn wait_for_full_data_queue(events: &mpsc::Receiver<Event>) {
    timeout(WAIT, async {
        while events.len() < 15 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("stream never filled its data queue");
    assert_eq!(events.len(), 15);
    assert_eq!(events.max_capacity(), 16);
}

#[tokio::test]
async fn cancelling_under_backpressure_disconnects_before_queue_is_drained() {
    let (server, sent, disconnected) = held_body(numbered_events());
    let (sender, cancel) = watch::channel(false);
    let mut events = open(&provider(&server), &request(), cancel).await;
    wait_for_signal(sent).await;
    wait_for_full_data_queue(&events).await;

    sender.send_replace(true);
    wait_for_signal(disconnected).await;

    for index in 0..15 {
        assert_text(&mut events, &index.to_string()).await;
    }
    assert_cancelled(&mut events).await;
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn dropping_receiver_under_backpressure_disconnects() {
    let (server, sent, disconnected) = held_body(numbered_events());
    let (_sender, cancel) = watch::channel(false);
    let events = open(&provider(&server), &request(), cancel).await;
    wait_for_signal(sent).await;
    wait_for_full_data_queue(&events).await;
    drop(events);
    wait_for_signal(disconnected).await;
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}
