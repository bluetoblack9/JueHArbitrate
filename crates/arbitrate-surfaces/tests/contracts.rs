//! Contract tests for M5 Plan 1 shared RPC and control-plane public interfaces.

use arbitrate_surfaces::{
    controlplane::{
        BoxFuture, ConvID, Frontend, FrontendError, Inbound, Reply, RunEvent, StreamSender,
    },
    rpc::{
        CODE_INTERNAL_ERROR, CODE_INVALID_PARAMS, CODE_INVALID_REQUEST, CODE_MEMORY_NOT_FOUND,
        CODE_METHOD_NOT_FOUND, CODE_PARSE_ERROR, CODE_PERMISSION_DENIED, CODE_PROJECT_NOT_FOUND,
        CODE_RATE_LIMITED, CODE_SESSION_NOT_FOUND, Registry, Request, Response, RpcError,
        raw_null_id,
    },
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use serde_json::{Value, json, value::RawValue};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

#[test]
fn rpc_error_codes_match_frozen_contract() {
    assert_eq!(CODE_PARSE_ERROR, -32700);
    assert_eq!(CODE_INVALID_REQUEST, -32600);
    assert_eq!(CODE_METHOD_NOT_FOUND, -32601);
    assert_eq!(CODE_INVALID_PARAMS, -32602);
    assert_eq!(CODE_INTERNAL_ERROR, -32603);
    assert_eq!(CODE_SESSION_NOT_FOUND, -32001);
    assert_eq!(CODE_MEMORY_NOT_FOUND, -32002);
    assert_eq!(CODE_PROJECT_NOT_FOUND, -32003);
    assert_eq!(CODE_PERMISSION_DENIED, -32004);
    assert_eq!(CODE_RATE_LIMITED, -32005);

    let err = RpcError::with_data(CODE_INVALID_PARAMS, "bad param", json!({"field": "sid"}));
    assert_eq!(err.to_string(), "json-rpc -32602: bad param");
    let serialized: Value = serde_json::to_value(&err).unwrap();
    assert_eq!(
        serialized,
        json!({"code": -32602, "message": "bad param", "data": {"field": "sid"}})
    );
    let plain: Value =
        serde_json::to_value(RpcError::new(CODE_METHOD_NOT_FOUND, "missing")).unwrap();
    assert!(plain.get("data").is_none());
}

#[test]
fn rpc_request_recovers_id_on_missing_fields_and_distinguishes_absent_vs_null_id() {
    // Missing method preserves id for -32600 echo.
    let missing_method: Request = serde_json::from_str(r#"{"jsonrpc":"2.0","id":4}"#).unwrap();
    assert!(!missing_method.is_notification());
    assert_eq!(missing_method.id.as_deref().map(RawValue::get), Some("4"));
    assert_eq!(
        missing_method.validate().unwrap_err().code,
        CODE_INVALID_REQUEST
    );

    // Missing jsonrpc preserves id for -32600 echo.
    let missing_version: Request =
        serde_json::from_str(r#"{"id":"req-3","method":"session/list"}"#).unwrap();
    assert!(!missing_version.is_notification());
    assert_eq!(
        missing_version.id.as_deref().map(RawValue::get),
        Some(r#""req-3""#)
    );
    assert_eq!(
        missing_version.validate().unwrap_err().code,
        CODE_INVALID_REQUEST
    );

    // Absent id = notification; serialize -> deserialize round-trip must omit "id" and remain notification.
    let notification: Request =
        serde_json::from_str(r#"{"jsonrpc":"2.0","method":"agent/event"}"#).unwrap();
    assert!(notification.is_notification());
    assert!(notification.validate().is_ok());
    let encoded_notif = serde_json::to_string(&notification).unwrap();
    let notif_val: Value = serde_json::from_str(&encoded_notif).unwrap();
    assert!(notif_val.get("id").is_none());
    assert!(notif_val.get("params").is_none());
    let decoded_notif: Request = serde_json::from_str(&encoded_notif).unwrap();
    assert!(decoded_notif.is_notification());

    // Explicit "id": null is a call, NOT a notification, and survives round-trip.
    let null_id_call: Request =
        serde_json::from_str(r#"{"jsonrpc":"2.0","id":null,"method":"session/list"}"#).unwrap();
    assert!(!null_id_call.is_notification());
    assert_eq!(null_id_call.id.as_deref().map(RawValue::get), Some("null"));
    let encoded_null = serde_json::to_string(&null_id_call).unwrap();
    let null_val: Value = serde_json::from_str(&encoded_null).unwrap();
    assert!(null_val.as_object().unwrap().contains_key("id"));
    assert_eq!(null_val["id"], Value::Null);
    let decoded_null: Request = serde_json::from_str(&encoded_null).unwrap();
    assert!(!decoded_null.is_notification());
    assert_eq!(decoded_null.id.as_deref().map(RawValue::get), Some("null"));

    // Number and string ids preserve exact raw representation.
    let num_req: Request =
        serde_json::from_str(r#"{"jsonrpc":"2.0","id":42,"method":"a/b","params":{"k":1}}"#)
            .unwrap();
    assert_eq!(num_req.id.as_deref().map(RawValue::get), Some("42"));
    assert_eq!(
        num_req.params.as_deref().map(RawValue::get),
        Some(r#"{"k":1}"#)
    );
}

#[test]
fn rpc_response_preserves_falsy_and_null_results_across_roundtrip() {
    let cases = [
        ("null", json!(null), "null"),
        ("zero", json!(0), "0"),
        ("false", json!(false), "false"),
        ("empty_string", json!(""), r#""""#),
    ];
    for (label, value, expected_raw) in cases {
        let id = RawValue::from_string("7".to_owned()).unwrap();
        let resp = Response::result(id, &value).unwrap();
        let encoded = serde_json::to_string(&resp).unwrap();
        let parsed: Value = serde_json::from_str(&encoded).unwrap();
        assert!(
            parsed.as_object().unwrap().contains_key("result"),
            "{label}: missing result key in {encoded}"
        );
        assert!(
            parsed.get("error").is_none(),
            "{label}: unexpected error key in {encoded}"
        );
        assert_eq!(parsed["id"], json!(7), "{label}");

        let roundtrip: Response = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            roundtrip.result.as_deref().map(RawValue::get),
            Some(expected_raw),
            "{label}: result lost on deserialize"
        );
        assert!(roundtrip.error.is_none());
    }

    let err_resp = Response::error(raw_null_id(), RpcError::new(CODE_PARSE_ERROR, "bad json"));
    let encoded_err: Value = serde_json::to_value(&err_resp).unwrap();
    assert_eq!(encoded_err["id"], Value::Null);
    assert!(encoded_err.get("result").is_none());
    assert_eq!(encoded_err["error"]["code"], json!(CODE_PARSE_ERROR));
}

#[tokio::test]
async fn rpc_registry_dispatches_overwrites_and_reports_method_not_found() {
    let mut reg = Registry::new();
    assert!(reg.is_empty());

    let missing = reg.dispatch("session/list", None).await.unwrap_err();
    assert_eq!(missing.code, CODE_METHOD_NOT_FOUND);
    assert!(missing.message.contains("session/list"));

    reg.register(
        "test/echo",
        Arc::new(|_| Box::pin(async { Ok(json!({"v": 1})) })),
    );
    assert!(reg.contains("test/echo"));
    assert_eq!(reg.len(), 1);
    assert_eq!(
        reg.dispatch("test/echo", None).await.unwrap(),
        json!({"v": 1})
    );

    // Last wire wins.
    reg.register(
        "test/echo",
        Arc::new(|params| {
            Box::pin(async move {
                let raw = params.map(|p| p.get().to_owned()).unwrap_or_default();
                Ok(json!({"v": 2, "raw": raw}))
            })
        }),
    );
    assert_eq!(reg.len(), 1);
    let params = RawValue::from_string(r#"{"x":9}"#.to_owned()).unwrap();
    assert_eq!(
        reg.dispatch("test/echo", Some(params)).await.unwrap(),
        json!({"v": 2, "raw": r#"{"x":9}"#})
    );
}

#[test]
fn conv_id_validates_split_and_serialization() {
    let plain = ConvID::new("web", "abc").unwrap();
    assert_eq!(plain.as_str(), "web:abc");
    assert_eq!(plain.frontend_name(), "web");
    assert_eq!(plain.native(), "abc");

    let with_colon = ConvID::new("feishu", "oc_a:b:c").unwrap();
    assert_eq!(with_colon.frontend_name(), "feishu");
    assert_eq!(with_colon.native(), "oc_a:b:c");
    assert_eq!(ConvID::parse("feishu:oc_a:b:c"), Some(with_colon.clone()));

    // Frontend prefix containing ':' and empty parts are rejected.
    assert!(ConvID::new("a:b", "c").is_none());
    assert!(ConvID::new("", "c").is_none());
    assert!(ConvID::new("web", "").is_none());
    for bad in ["", "nocolon", ":native", "frontend:"] {
        assert!(ConvID::parse(bad).is_none(), "expected invalid: {bad:?}");
        let encoded = serde_json::to_string(bad).unwrap();
        assert!(
            serde_json::from_str::<ConvID>(&encoded).is_err(),
            "deserialize must reject {bad:?}"
        );
    }

    let encoded = serde_json::to_string(&with_colon).unwrap();
    assert_eq!(encoded, r#""feishu:oc_a:b:c""#);
    assert_eq!(
        serde_json::from_str::<ConvID>(&encoded).unwrap(),
        with_colon
    );
}

#[test]
fn run_event_deserializes_sparse_cli_json_lines() {
    let agent_start: RunEvent =
        serde_json::from_str(r#"{"type":"agent_start","model":"deepseek-chat"}"#).unwrap();
    assert_eq!(agent_start.kind, "agent_start");
    assert_eq!(agent_start.model, "deepseek-chat");
    assert_eq!(agent_start.prompt_tokens, 0);

    let tool_end: RunEvent = serde_json::from_str(
        r#"{"type":"tool_end","id":"t1","name":"write","result":"ok","bytes":2}"#,
    )
    .unwrap();
    assert_eq!(tool_end.kind, "tool_end");
    assert_eq!(tool_end.id, "t1");
    assert_eq!(tool_end.name, "write");
    assert_eq!(tool_end.result, "ok");
    assert_eq!(tool_end.bytes, 2);

    let turn_end: RunEvent = serde_json::from_str(
        r#"{"type":"turn_end","index":2,"tool_calls":1,"prompt_tokens":100,"completion_tokens":20,"cache_hit_tokens":80}"#,
    )
    .unwrap();
    assert_eq!(turn_end.index, 2);
    assert_eq!(turn_end.tool_calls, 1);
    assert_eq!(turn_end.prompt_tokens, 100);
    assert_eq!(turn_end.completion_tokens, 20);
    assert_eq!(turn_end.cache_hit_tokens, 80);

    let agent_end: RunEvent = serde_json::from_str(
        r#"{"type":"agent_end","turns":3,"tool_calls":4,"session_id":"20261230-120000-abcdef0123456789"}"#,
    )
    .unwrap();
    assert_eq!(agent_end.turns, 3);
    assert_eq!(agent_end.session_id, "20261230-120000-abcdef0123456789");

    // Default + sparse serialization omits empty/zero/false fields.
    let sparse = RunEvent {
        kind: "text_delta".to_owned(),
        delta: "hi".to_owned(),
        ..Default::default()
    };
    assert_eq!(
        serde_json::to_value(&sparse).unwrap(),
        json!({"type": "text_delta", "delta": "hi"})
    );
}

struct StubFrontend {
    replies: Arc<Mutex<Vec<(ConvID, Reply)>>>,
    events: Arc<Mutex<Vec<(ConvID, RunEvent)>>>,
    enable_stream: bool,
}

struct StubStream(Arc<Mutex<Vec<(ConvID, RunEvent)>>>);

impl StreamSender for StubStream {
    fn send_stream<'a>(
        &'a self,
        cancel: CancelSignal,
        conv: &'a ConvID,
        event: RunEvent,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(FrontendError::from("cancelled"));
            }
            self.0.lock().unwrap().push((conv.clone(), event));
            Ok(())
        })
    }
}

impl Frontend for StubFrontend {
    fn name(&self) -> &str {
        "stub"
    }

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<Inbound>,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            let msg = Inbound {
                conv: ConvID::new("stub", "c1").unwrap(),
                text: "hello".to_owned(),
                sender: "u1".to_owned(),
                event_id: "e1".to_owned(),
                direct_at: true,
            };
            let _ = inbound.send(msg).await;
            cancel.cancelled().await;
            Ok(())
        })
    }

    fn send<'a>(
        &'a self,
        cancel: CancelSignal,
        conv: &'a ConvID,
        reply: Reply,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(FrontendError::from("cancelled"));
            }
            self.replies.lock().unwrap().push((conv.clone(), reply));
            Ok(())
        })
    }

    fn stream_sender(&self) -> Option<Arc<dyn StreamSender>> {
        self.enable_stream
            .then(|| Arc::new(StubStream(Arc::clone(&self.events))) as Arc<dyn StreamSender>)
    }
}

#[tokio::test]
async fn frontend_and_optional_stream_sender_honor_cancellation() {
    let replies = Arc::new(Mutex::new(Vec::new()));
    let events = Arc::new(Mutex::new(Vec::new()));
    let plain = StubFrontend {
        replies: Arc::clone(&replies),
        events: Arc::clone(&events),
        enable_stream: false,
    };
    assert!(plain.stream_sender().is_none());

    let streaming = Arc::new(StubFrontend {
        replies: Arc::clone(&replies),
        events: Arc::clone(&events),
        enable_stream: true,
    });
    assert_eq!(streaming.name(), "stub");
    let sender = streaming.stream_sender().expect("streaming enabled");

    let (source, signal) = CancelSource::new();
    let (tx, mut rx) = mpsc::channel(4);
    let fe = Arc::clone(&streaming);
    let run_sig = signal.clone();
    let handle = tokio::spawn(async move { fe.run(run_sig, tx).await });

    let inbound = rx.recv().await.expect("inbound delivered");
    assert_eq!(inbound.conv, ConvID::new("stub", "c1").unwrap());
    assert!(inbound.direct_at);

    sender
        .send_stream(
            signal.clone(),
            &inbound.conv,
            RunEvent {
                kind: "text_delta".to_owned(),
                delta: "chunk".to_owned(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    streaming
        .send(
            signal.clone(),
            &inbound.conv,
            Reply {
                text: "done".to_owned(),
            },
        )
        .await
        .unwrap();

    source.cancel();
    handle.await.unwrap().unwrap();
    assert_eq!(events.lock().unwrap().len(), 1);
    assert_eq!(replies.lock().unwrap().len(), 1);

    // Cancelled send / send_stream observes cancellation.
    assert!(
        streaming
            .send(
                signal.clone(),
                &inbound.conv,
                Reply {
                    text: "late".to_owned()
                }
            )
            .await
            .is_err()
    );
    assert!(
        sender
            .send_stream(signal, &inbound.conv, RunEvent::default())
            .await
            .is_err()
    );
}
