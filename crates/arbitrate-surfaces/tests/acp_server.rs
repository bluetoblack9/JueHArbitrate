use arbitrate_surfaces::acp::server::{
    AgentCapabilities, Backend, BoxFuture, ConfigOption, ConfigSelectOption, ContentBlock,
    InitializeParams, InitializeResult, NewSessionParams, NewSessionResult, PromptParams,
    PromptResult, Server, SessionUpdate, SetConfigOptionParams, SetConfigOptionResult, UpdateSink,
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream},
    sync::Notify,
};

type PromptHandler = Arc<
    dyn Fn(
            CancelSignal,
            PromptParams,
            UpdateSink,
        ) -> BoxFuture<'static, Result<PromptResult, String>>
        + Send
        + Sync,
>;
type SetConfigHandler =
    Arc<dyn Fn(SetConfigOptionParams) -> Result<SetConfigOptionResult, String> + Send + Sync>;
type NewSessionHandler =
    Arc<dyn Fn(NewSessionParams) -> Result<NewSessionResult, String> + Send + Sync>;

#[derive(Default)]
struct FakeBackend {
    menu: Mutex<Option<Vec<ConfigOption>>>,
    prompt: Option<PromptHandler>,
    set_config: Option<SetConfigHandler>,
    new_session: Option<NewSessionHandler>,
}

impl Backend for FakeBackend {
    fn initialize(&self, params: InitializeParams) -> InitializeResult {
        InitializeResult {
            protocol_version: params.protocol_version,
            agent_capabilities: AgentCapabilities {
                load_session: true,
                ..Default::default()
            },
        }
    }

    fn new_session<'a>(
        &'a self,
        params: NewSessionParams,
    ) -> BoxFuture<'a, Result<NewSessionResult, String>> {
        let res = if let Some(handler) = &self.new_session {
            handler(params)
        } else {
            Ok(NewSessionResult {
                session_id: "sess-1".to_owned(),
                config_options: self.menu.lock().unwrap().clone(),
            })
        };
        Box::pin(async move { res })
    }

    fn prompt<'a>(
        &'a self,
        cancel: CancelSignal,
        params: PromptParams,
        updates: UpdateSink,
    ) -> BoxFuture<'a, Result<PromptResult, String>> {
        if let Some(handler) = &self.prompt {
            handler(cancel, params, updates)
        } else {
            Box::pin(async {
                Ok(PromptResult {
                    stop_reason: "end_turn".to_owned(),
                })
            })
        }
    }

    fn set_config_option<'a>(
        &'a self,
        params: SetConfigOptionParams,
    ) -> BoxFuture<'a, Result<SetConfigOptionResult, String>> {
        let res = if let Some(handler) = &self.set_config {
            handler(params)
        } else {
            Ok(SetConfigOptionResult {
                config_options: self.menu.lock().unwrap().clone().unwrap_or_default(),
            })
        };
        Box::pin(async move { res })
    }
}

fn test_menu() -> Vec<ConfigOption> {
    vec![ConfigOption {
        id: "model".to_owned(),
        name: "Model".to_owned(),
        category: "model".to_owned(),
        kind: "select".to_owned(),
        current_value: "deepseek:deepseek-flash".to_owned(),
        options: vec![
            ConfigSelectOption {
                value: "deepseek:deepseek-flash".to_owned(),
                name: "deepseek-flash (V4.1-Flash)".to_owned(),
            },
            ConfigSelectOption {
                value: "glm:glm-5.3".to_owned(),
                name: "glm-5.3 (GLM)".to_owned(),
            },
        ],
    }]
}

struct Harness {
    client_w: DuplexStream,
    client_r: BufReader<DuplexStream>,
    cancel: CancelSource,
    task: tokio::task::JoinHandle<Result<(), String>>,
}

impl Harness {
    fn start(backend: FakeBackend) -> Self {
        let (client_w, server_r) = tokio::io::duplex(64 * 1024);
        let (server_w, client_r) = tokio::io::duplex(64 * 1024);
        let (cancel, signal) = CancelSource::new();
        let srv = Server::new(BufReader::new(server_r), server_w, Arc::new(backend));
        let task = tokio::spawn(async move { srv.serve(signal).await });
        Self {
            client_w,
            client_r: BufReader::new(client_r),
            cancel,
            task,
        }
    }

    async fn send_raw(&mut self, line: &str) {
        self.client_w.write_all(line.as_bytes()).await.unwrap();
        self.client_w.write_all(b"\n").await.unwrap();
        self.client_w.flush().await.unwrap();
    }

    async fn send(&mut self, value: Value) {
        let text = serde_json::to_string(&value).unwrap();
        self.send_raw(&text).await;
    }

    async fn read(&mut self) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(2), self.client_r.read_line(&mut line))
            .await
            .expect("timed out reading ACP message")
            .unwrap();
        assert!(n > 0, "unexpected EOF from ACP server");
        serde_json::from_str(line.trim()).unwrap()
    }

    async fn close_and_join(self) -> Result<(), String> {
        drop(self.client_w);
        tokio::time::timeout(Duration::from_secs(2), self.task)
            .await
            .expect("timed out joining ACP server")
            .unwrap()
    }
}

#[tokio::test]
async fn server_initialize_handshake() {
    let mut h = Harness::start(FakeBackend::default());
    h.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}))
        .await;
    let msg = h.read().await;
    assert_eq!(msg["id"], 1);
    let res: InitializeResult = serde_json::from_value(msg["result"].clone()).unwrap();
    assert_eq!(res.protocol_version, 1);
    assert!(res.agent_capabilities.load_session);
    h.close_and_join().await.unwrap();
}

#[tokio::test]
async fn server_new_session() {
    let mut h = Harness::start(FakeBackend::default());
    h.send(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/x"}}))
        .await;
    let msg = h.read().await;
    let res: NewSessionResult = serde_json::from_value(msg["result"].clone()).unwrap();
    assert_eq!(res.session_id, "sess-1");
    assert!(res.config_options.is_none());
    assert!(msg["result"]["configOptions"].is_null());
    h.close_and_join().await.unwrap();
}

#[tokio::test]
async fn server_prompt_streams_updates_then_result() {
    let backend = FakeBackend {
        prompt: Some(Arc::new(|_cancel, params, updates| {
            Box::pin(async move {
                updates
                    .send(SessionUpdate {
                        session_id: params.session_id.clone(),
                        update: json!({"kind": "chunk", "text": params.prompt_text()}),
                    })
                    .await;
                updates
                    .send(SessionUpdate {
                        session_id: params.session_id,
                        update: json!({"kind": "chunk", "text": "more"}),
                    })
                    .await;
                Ok(PromptResult {
                    stop_reason: "end_turn".to_owned(),
                })
            })
        })),
        ..Default::default()
    };
    let mut h = Harness::start(backend);
    h.send(json!({
        "jsonrpc":"2.0",
        "id":3,
        "method":"session/prompt",
        "params":{"sessionId":"s","prompt":[{"type":"text","text":"hi there"}]}
    }))
    .await;

    let mut updates = 0;
    loop {
        let msg = h.read().await;
        if let Some(res) = msg.get("result") {
            let parsed: PromptResult = serde_json::from_value(res.clone()).unwrap();
            assert_eq!(parsed.stop_reason, "end_turn");
            assert_eq!(msg["id"], 3);
            break;
        }
        assert_eq!(msg["method"], "session/update");
        updates += 1;
        assert!(updates <= 5, "too many updates without result");
    }
    assert_eq!(updates, 2);
    h.close_and_join().await.unwrap();
}

#[test]
fn prompt_params_text_and_image_blocks() {
    let p = PromptParams {
        session_id: "s".to_owned(),
        prompt: vec![
            ContentBlock {
                block_type: "text".to_owned(),
                text: "a".to_owned(),
                ..Default::default()
            },
            ContentBlock {
                block_type: "image".to_owned(),
                ..Default::default()
            },
            ContentBlock {
                block_type: "text".to_owned(),
                text: "b".to_owned(),
                ..Default::default()
            },
        ],
    };
    assert_eq!(p.prompt_text(), "a\nb");

    let p2 = PromptParams {
        session_id: "s".to_owned(),
        prompt: vec![
            ContentBlock {
                block_type: "text".to_owned(),
                text: "look at this".to_owned(),
                ..Default::default()
            },
            ContentBlock {
                block_type: "image".to_owned(),
                data: "Zm9v".to_owned(),
                mime_type: "image/png".to_owned(),
                ..Default::default()
            },
            ContentBlock {
                block_type: "image".to_owned(),
                data: String::new(),
                mime_type: "image/png".to_owned(),
                ..Default::default()
            },
            ContentBlock {
                block_type: "image".to_owned(),
                data: "YmFy".to_owned(),
                mime_type: "image/jpeg".to_owned(),
                ..Default::default()
            },
        ],
    };
    let imgs = p2.image_blocks();
    assert_eq!(imgs.len(), 2);
    assert_eq!(imgs[0].mime_type, "image/png");
    assert_eq!(imgs[1].mime_type, "image/jpeg");
    assert_eq!(p2.prompt_text(), "look at this");
}

#[tokio::test]
async fn server_cancel_and_null_prompt_tolerance() {
    let started = Arc::new(Notify::new());
    let started_clone = Arc::clone(&started);
    let backend = FakeBackend {
        prompt: Some(Arc::new(move |cancel, _params, _updates| {
            let started = Arc::clone(&started_clone);
            Box::pin(async move {
                started.notify_one();
                cancel.cancelled().await;
                Err("context canceled".to_owned())
            })
        })),
        ..Default::default()
    };
    let mut h = Harness::start(backend);
    // Explicitly send `"prompt": null` matching Go nil-slice encoding.
    h.send(json!({
        "jsonrpc":"2.0",
        "id":4,
        "method":"session/prompt",
        "params":{"sessionId":"s","prompt":null}
    }))
    .await;
    started.notified().await;
    h.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s"}}))
        .await;

    let msg = h.read().await;
    let res: PromptResult = serde_json::from_value(msg["result"].clone()).unwrap();
    assert_eq!(res.stop_reason, "cancelled");
    h.close_and_join().await.unwrap();
}

#[tokio::test]
async fn server_unknown_method_error_notification_ignored_and_id_echo() {
    let mut h = Harness::start(FakeBackend::default());
    // Unknown notification (no id): silently ignored.
    h.send(json!({"jsonrpc":"2.0","method":"unknown/notify","params":{}}))
        .await;
    // Unknown request with numeric id.
    h.send(json!({"jsonrpc":"2.0","id":5,"method":"frobnicate","params":{}}))
        .await;
    let msg = h.read().await;
    assert_eq!(msg["id"], 5);
    assert_eq!(msg["error"]["code"], -32601);

    // String id and explicit null id are echoed verbatim.
    h.send(json!({"jsonrpc":"2.0","id":"req-str","method":"initialize","params":{"protocolVersion":1}}))
        .await;
    let msg_str = h.read().await;
    assert_eq!(msg_str["id"], "req-str");

    h.send(json!({"jsonrpc":"2.0","id":null,"method":"initialize","params":{"protocolVersion":1}}))
        .await;
    let msg_null = h.read().await;
    assert!(msg_null.get("id").is_some_and(Value::is_null));

    h.close_and_join().await.unwrap();
}

#[tokio::test]
async fn server_clean_shutdown_on_eof_cancels_in_flight_prompt() {
    let started = Arc::new(Notify::new());
    let started_clone = Arc::clone(&started);
    let cancelled_seen = Arc::new(Mutex::new(false));
    let cancelled_flag = Arc::clone(&cancelled_seen);
    let backend = FakeBackend {
        prompt: Some(Arc::new(move |cancel, _params, _updates| {
            let started = Arc::clone(&started_clone);
            let flag = Arc::clone(&cancelled_flag);
            Box::pin(async move {
                started.notify_one();
                cancel.cancelled().await;
                *flag.lock().unwrap() = true;
                Err("cancelled".to_owned())
            })
        })),
        ..Default::default()
    };
    let mut h = Harness::start(backend);
    h.send(json!({"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{"sessionId":"s"}}))
        .await;
    started.notified().await;
    h.close_and_join().await.unwrap();
    assert!(*cancelled_seen.lock().unwrap());
}

#[tokio::test]
async fn server_cancel_signal_interrupts_idle_read_and_returns_ok() {
    let h = Harness::start(FakeBackend::default());
    // Keep client_w open so read_line is blocked waiting for input.
    let _keep_open = h.client_w;
    h.cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(2), h.task)
        .await
        .expect("serve must exit promptly on CancelSignal")
        .unwrap();
    assert!(res.is_ok(), "cancel shutdown should return Ok(()): {res:?}");
}

#[tokio::test]
async fn server_malformed_json_returns_err() {
    let mut h = Harness::start(FakeBackend::default());
    h.send_raw("{not valid json").await;
    let res = h.close_and_join().await;
    assert!(res.is_err(), "malformed JSON must return Err");
}

#[tokio::test]
async fn server_new_session_carries_flattened_config_options() {
    let h_backend = FakeBackend {
        menu: Mutex::new(Some(test_menu())),
        ..Default::default()
    };
    let mut h = Harness::start(h_backend);
    h.send(json!({"jsonrpc":"2.0","id":6,"method":"session/new","params":{"cwd":"/x"}}))
        .await;
    let msg = h.read().await;
    let res: NewSessionResult = serde_json::from_value(msg["result"].clone()).unwrap();
    let opts = res.config_options.expect("configOptions");
    assert_eq!(opts.len(), 1);
    assert_eq!(opts[0].id, "model");
    assert_eq!(opts[0].kind, "select");
    assert_eq!(opts[0].current_value, "deepseek:deepseek-flash");
    assert_eq!(opts[0].options.len(), 2);

    // Flattened wire shape required by ACP clients.
    let wire_opt = msg["result"]["configOptions"][0].as_object().unwrap();
    for key in ["id", "name", "type", "currentValue", "options"] {
        assert!(wire_opt.contains_key(key), "missing wire key {key}");
    }
    h.close_and_join().await.unwrap();
}

#[tokio::test]
async fn server_set_config_option_success_error_and_boolean_rejected() {
    let menu = Arc::new(Mutex::new(test_menu()));
    let got = Arc::new(Mutex::new(None));
    let menu_c = Arc::clone(&menu);
    let got_c = Arc::clone(&got);
    let backend = FakeBackend {
        menu: Mutex::new(Some(test_menu())),
        set_config: Some(Arc::new(move |params| {
            *got_c.lock().unwrap() = Some(params.clone());
            let mut m = menu_c.lock().unwrap();
            m[0].current_value = params.value;
            Ok(SetConfigOptionResult {
                config_options: m.clone(),
            })
        })),
        ..Default::default()
    };
    let mut h = Harness::start(backend);
    h.send(json!({
        "jsonrpc":"2.0",
        "id":7,
        "method":"session/set_config_option",
        "params":{"sessionId":"sess-1","configId":"model","value":"glm:glm-5.3"}
    }))
    .await;
    let msg = h.read().await;
    let res: SetConfigOptionResult = serde_json::from_value(msg["result"].clone()).unwrap();
    assert_eq!(res.config_options[0].current_value, "glm:glm-5.3");
    let captured = got.lock().unwrap().clone().unwrap();
    assert_eq!(captured.config_id, "model");
    assert_eq!(captured.value, "glm:glm-5.3");

    // Boolean payload rejected with -32602.
    h.send(json!({
        "jsonrpc":"2.0",
        "id":9,
        "method":"session/set_config_option",
        "params":{"sessionId":"sess-1","configId":"model","type":"boolean","value":true}
    }))
    .await;
    let bool_msg = h.read().await;
    assert_eq!(bool_msg["error"]["code"], -32602);

    // Bad prompt params (missing params and non-array prompt) rejected with -32602.
    h.send(json!({"jsonrpc":"2.0","id":10,"method":"session/prompt"}))
        .await;
    assert_eq!(h.read().await["error"]["code"], -32602);
    h.send(json!({"jsonrpc":"2.0","id":11,"method":"session/prompt","params":{"sessionId":"s","prompt":"not-an-array"}}))
        .await;
    assert_eq!(h.read().await["error"]["code"], -32602);
    h.close_and_join().await.unwrap();

    // Backend error maps to -32000.
    let err_backend = FakeBackend {
        set_config: Some(Arc::new(|_| Err("backend failed".to_owned()))),
        ..Default::default()
    };
    let mut h2 = Harness::start(err_backend);
    h2.send(json!({
        "jsonrpc":"2.0",
        "id":8,
        "method":"session/set_config_option",
        "params":{"sessionId":"s","configId":"nope","value":"x"}
    }))
    .await;
    let err_msg = h2.read().await;
    assert_eq!(err_msg["error"]["code"], -32000);
    h2.close_and_join().await.unwrap();
}

#[tokio::test]
async fn server_rejects_set_config_new_session_and_second_prompt_in_flight_then_allows_immediately()
{
    let started = Arc::new(Notify::new());
    let started_c = Arc::clone(&started);
    let set_called = Arc::new(Mutex::new(0usize));
    let set_called_c = Arc::clone(&set_called);
    let new_called = Arc::new(Mutex::new(0usize));
    let new_called_c = Arc::clone(&new_called);

    let backend = FakeBackend {
        menu: Mutex::new(Some(test_menu())),
        prompt: Some(Arc::new(move |cancel, _params, _updates| {
            let started = Arc::clone(&started_c);
            Box::pin(async move {
                started.notify_one();
                cancel.cancelled().await;
                Err("cancelled".to_owned())
            })
        })),
        set_config: Some(Arc::new(move |params| {
            *set_called_c.lock().unwrap() += 1;
            let mut m = test_menu();
            m[0].current_value = params.value;
            Ok(SetConfigOptionResult { config_options: m })
        })),
        new_session: Some(Arc::new(move |_| {
            *new_called_c.lock().unwrap() += 1;
            Ok(NewSessionResult {
                session_id: "sess-2".to_owned(),
                config_options: Some(test_menu()),
            })
        })),
    };

    let mut h = Harness::start(backend);
    h.send(
        json!({"jsonrpc":"2.0","id":10,"method":"session/prompt","params":{"sessionId":"sess-1"}}),
    )
    .await;
    started.notified().await;

    // 1. set_config_option rejected while prompt is in flight.
    h.send(json!({
        "jsonrpc":"2.0",
        "id":11,
        "method":"session/set_config_option",
        "params":{"sessionId":"sess-1","configId":"model","value":"glm:glm-5.3"}
    }))
    .await;
    let m11 = h.read().await;
    assert_eq!(m11["id"], 11);
    assert_eq!(m11["error"]["code"], -32000);
    assert_eq!(*set_called.lock().unwrap(), 0);

    // 2. session/new rejected while prompt is in flight.
    h.send(json!({"jsonrpc":"2.0","id":12,"method":"session/new","params":{"cwd":"/other"}}))
        .await;
    let m12 = h.read().await;
    assert_eq!(m12["id"], 12);
    assert_eq!(m12["error"]["code"], -32000);
    assert_eq!(*new_called.lock().unwrap(), 0);

    // 3. Second concurrent session/prompt rejected without clobbering active cancel.
    h.send(
        json!({"jsonrpc":"2.0","id":13,"method":"session/prompt","params":{"sessionId":"sess-1"}}),
    )
    .await;
    let m13 = h.read().await;
    assert_eq!(m13["id"], 13);
    assert_eq!(m13["error"]["code"], -32000);

    // 4. Cancel the original prompt; immediately after receiving its reply,
    // set_config_option must succeed with zero deregistration race.
    h.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"sess-1"}}))
        .await;
    let m10 = h.read().await;
    assert_eq!(m10["id"], 10);
    assert_eq!(m10["result"]["stopReason"], "cancelled");

    h.send(json!({
        "jsonrpc":"2.0",
        "id":14,
        "method":"session/set_config_option",
        "params":{"sessionId":"sess-1","configId":"model","value":"glm:glm-5.3"}
    }))
    .await;
    let m14 = h.read().await;
    assert_eq!(m14["id"], 14);
    assert_eq!(
        m14["result"]["configOptions"][0]["currentValue"],
        "glm:glm-5.3"
    );
    assert_eq!(*set_called.lock().unwrap(), 1);

    h.close_and_join().await.unwrap();
}

#[tokio::test]
async fn server_prompt_error_returns_server_error_not_cancelled() {
    let backend = FakeBackend {
        prompt: Some(Arc::new(|_cancel, _params, _updates| {
            Box::pin(async { Err("provider returned 500".to_owned()) })
        })),
        ..Default::default()
    };
    let mut h = Harness::start(backend);
    h.send(json!({
        "jsonrpc": "2.0",
        "id": 21,
        "method": "session/prompt",
        "params": {"sessionId": "sess-err", "prompt": [{"type": "text", "text": "boom"}]}
    }))
    .await;
    let reply = h.read().await;
    assert_eq!(reply["id"], 21);
    assert_eq!(reply["error"]["code"], -32000, "got {reply}");
    assert!(
        reply["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("provider returned 500")),
        "got {reply}"
    );
    h.close_and_join().await.unwrap();
}

#[tokio::test]
async fn server_cancel_signal_interrupts_in_flight_prompt_and_returns_ok() {
    let started = Arc::new(Notify::new());
    let started_clone = Arc::clone(&started);
    let saw_cancel = Arc::new(Mutex::new(false));
    let saw_cancel_clone = Arc::clone(&saw_cancel);
    let backend = FakeBackend {
        prompt: Some(Arc::new(move |cancel, _params, _updates| {
            let started = Arc::clone(&started_clone);
            let saw_cancel = Arc::clone(&saw_cancel_clone);
            Box::pin(async move {
                started.notify_one();
                cancel.cancelled().await;
                *saw_cancel.lock().unwrap() = true;
                Err("cancelled".to_owned())
            })
        })),
        ..Default::default()
    };
    let mut h = Harness::start(backend);
    h.send(json!({
        "jsonrpc": "2.0",
        "id": 22,
        "method": "session/prompt",
        "params": {"sessionId": "sess-inflight-cancel", "prompt": [{"type": "text", "text": "wait"}]}
    }))
    .await;
    started.notified().await;
    // Keep client_w open while signalling server shutdown; serve must cancel the
    // in-flight prompt, reclaim its task, and return Ok(()) promptly.
    let _keep_open = h.client_w;
    h.cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(2), h.task)
        .await
        .expect("serve must exit promptly on CancelSignal while prompt is in flight")
        .unwrap();
    assert!(res.is_ok(), "cancel shutdown should return Ok(()): {res:?}");
    assert!(
        *saw_cancel.lock().unwrap(),
        "in-flight prompt must observe cancel"
    );
}
