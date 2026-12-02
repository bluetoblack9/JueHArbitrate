#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::time::Duration;

use arbitrate_core::types::{FilePart, ImagePart, Message, ToolCall};
use arbitrate_deepseek::wire::{
    ChatRequest, MODEL_V41_FLASH, ResponseFormat, SAFETY_CHECK_HIGH, SafetyCheck, StreamOptions,
    ThinkingMode, Tool, ToolFunction, encode_chat,
};
use arbitrate_deepseek::{
    Client, FimRequest, SearchRequest, TTS_AUDIO_WAV, TTS_VOICE_STELLA, TtsRequest,
    strip_reasoning_content,
};
use mock_http::{MockHttp, Reply};
use serde_json::json;
use tokio::sync::watch;

const GOLDEN_CHAT_NON_STREAM: &[u8] = br#"{"model":"deepseek-flash","messages":[{"role":"system","content":"Stay concise."},{"role":"user","content":[{"type":"text","text":"Review these assets."},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}},{"type":"file","file_id":"file-123"}]},{"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"a\":1,\"b\":2}"}}],"reasoning_content":"keep-with-tool-call"},{"role":"tool","content":"found","name":"lookup","tool_call_id":"call_1"},{"role":"assistant","content":"Done."}],"temperature":0.25,"top_p":0.9,"max_tokens":2048,"tools":[{"type":"function","function":{"name":"alpha","description":"First tool","parameters":{"properties":{"x":{"type":"string"}},"type":"object"}}},{"type":"function","function":{"name":"beta","description":"Second tool","parameters":{"properties":{"n":{"type":"integer"}},"type":"object"}}}],"tool_choice":"auto","response_format":{"type":"text"},"stream_options":{"include_usage":true},"thinking":{"type":"enabled"},"reasoning_effort":"high","safety_check":{"level":"high"}}"#;

const GOLDEN_CHAT_STREAM: &[u8] = br#"{"model":"deepseek-flash","messages":[{"role":"system","content":"Stay concise."},{"role":"user","content":[{"type":"text","text":"Review these assets."},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}},{"type":"file","file_id":"file-123"}]},{"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"a\":1,\"b\":2}"}}],"reasoning_content":"keep-with-tool-call"},{"role":"tool","content":"found","name":"lookup","tool_call_id":"call_1"},{"role":"assistant","content":"Done."}],"stream":true,"temperature":0.25,"top_p":0.9,"max_tokens":2048,"tools":[{"type":"function","function":{"name":"alpha","description":"First tool","parameters":{"properties":{"x":{"type":"string"}},"type":"object"}}},{"type":"function","function":{"name":"beta","description":"Second tool","parameters":{"properties":{"n":{"type":"integer"}},"type":"object"}}}],"tool_choice":"auto","response_format":{"type":"text"},"stream_options":{"include_usage":true},"thinking":{"type":"enabled"},"reasoning_effort":"high","safety_check":{"level":"high"}}"#;

const GOLDEN_FIM: &[u8] =
    br#"{"model":"deepseek-flash","prompt":"fn f()","suffix":"}","max_tokens":32,"temperature":0.0,"stop":["\n"]}"#;
const GOLDEN_SEARCH: &[u8] = br#"{"query":"arbitrate","count":5}"#;
const GOLDEN_TTS: &str = r#"{"text":"测试","voice_id":"stella","format":"wav"}"#;

fn complex_chat_request(stream: bool) -> ChatRequest {
    let raw_history = vec![
        Message {
            role: "system".into(),
            content: "Stay concise.".into(),
            reasoning_content: "must-strip-system".into(),
            predicted_next: "must-strip-prediction".into(),
            ..Message::default()
        },
        Message {
            role: "user".into(),
            content: "Review these assets.".into(),
            images: vec![ImagePart {
                asset: "img-a".into(),
                url: "data:image/png;base64,AA==".into(),
            }],
            files: vec![FilePart {
                asset: "doc-a".into(),
                file_id: "file-123".into(),
                expires_at: 0,
                purpose: "text_recognition".into(),
            }],
            predicted_next: "must-strip-user".into(),
            ..Message::default()
        },
        Message {
            role: "assistant".into(),
            content: String::new(),
            reasoning_content: "keep-with-tool-call".into(),
            predicted_next: "must-strip-assistant".into(),
            tool_calls: vec![ToolCall {
                index: Some(0),
                id: "call_1".into(),
                kind: "function".into(),
                name: "lookup".into(),
                arguments: r#"{"a":1,"b":2}"#.into(),
            }],
            ..Message::default()
        },
        Message {
            role: "tool".into(),
            content: "found".into(),
            name: "lookup".into(),
            tool_call_id: "call_1".into(),
            reasoning_content: "must-strip-tool".into(),
            ..Message::default()
        },
        Message {
            role: "assistant".into(),
            content: "Done.".into(),
            reasoning_content: "must-strip-plain-assistant".into(),
            ..Message::default()
        },
    ];
    let prepared = strip_reasoning_content(&raw_history);
    assert_eq!(raw_history[0].predicted_next, "must-strip-prediction");
    assert_eq!(prepared[2].reasoning_content, "keep-with-tool-call");
    assert!(prepared[4].reasoning_content.is_empty());

    ChatRequest {
        model: MODEL_V41_FLASH.into(),
        messages: prepared,
        stream,
        temperature: Some(0.25),
        top_p: Some(0.9),
        max_tokens: 2048,
        tools: vec![
            Tool {
                kind: "function".into(),
                function: ToolFunction {
                    name: "alpha".into(),
                    description: "First tool".into(),
                    parameters: Some(
                        json!({"type": "object", "properties": {"x": {"type": "string"}}}),
                    ),
                },
            },
            Tool {
                kind: "function".into(),
                function: ToolFunction {
                    name: "beta".into(),
                    description: "Second tool".into(),
                    parameters: Some(
                        json!({"type": "object", "properties": {"n": {"type": "integer"}}}),
                    ),
                },
            },
        ],
        tool_choice: Some(json!("auto")),
        response_format: Some(ResponseFormat {
            kind: "text".into(),
        }),
        stream_options: Some(StreamOptions {
            include_usage: true,
        }),
        thinking: Some(ThinkingMode {
            kind: "enabled".into(),
        }),
        reasoning_effort: "high".into(),
        safety_check: Some(SafetyCheck {
            level: SAFETY_CHECK_HIGH.into(),
        }),
    }
}

#[test]
fn deepseek_chat_request_encoding_matches_fixed_golden_bytes() {
    for _ in 0..8 {
        assert_eq!(
            encode_chat(&complex_chat_request(false)).unwrap(),
            GOLDEN_CHAT_NON_STREAM
        );
        assert_eq!(
            encode_chat(&complex_chat_request(true)).unwrap(),
            GOLDEN_CHAT_STREAM
        );
    }
}

#[tokio::test]
async fn deepseek_all_json_endpoints_send_exact_golden_bytes_across_fresh_clients() {
    let chat_body = concat!(
        r#"{"id":"chat-1","choices":[{"index":0,"#,
        r#""message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#,
    );
    let chat_reply = || Reply::Json {
        status: 200,
        body: chat_body.into(),
    };
    let stream_chunk = concat!(
        r#"data: {"choices":[{"index":0,"#,
        r#""delta":{"content":"ok"},"finish_reason":"stop"}]}"#,
        "\n\n",
    );
    let stream_reply = || Reply::Sse {
        chunks: vec![stream_chunk.into(), "data: [DONE]\n\n".into()],
        delay_ms: 0,
    };
    let server = MockHttp::start(vec![
        chat_reply(),
        chat_reply(),
        stream_reply(),
        stream_reply(),
        Reply::Json {
            status: 200,
            body: r#"{"choices":[{"text":"a"}]}"#.into(),
        },
        Reply::Json {
            status: 200,
            body: r#"{"choices":[{"text":"a"}]}"#.into(),
        },
        Reply::Json {
            status: 200,
            body: r#"{"results":[]}"#.into(),
        },
        Reply::Json {
            status: 200,
            body: r#"{"results":[]}"#.into(),
        },
        Reply::Bytes {
            content_type: "application/octet-stream".into(),
            body: b"wav".to_vec(),
        },
        Reply::Bytes {
            content_type: "application/octet-stream".into(),
            body: b"wav".to_vec(),
        },
    ]);
    let make_client = || {
        Client::with_options(
            "fixture-key".into(),
            format!("http://{}/proxy", server.addr).parse().unwrap(),
            Duration::from_secs(5),
            reqwest::Client::builder().no_proxy(),
        )
        .unwrap()
    };
    let (_tx, mut cancel) = watch::channel(false);
    let chat_req = complex_chat_request(true);
    let stream_req = complex_chat_request(false);
    let fim = FimRequest {
        prompt: "fn f()".into(),
        suffix: "}".into(),
        max_tokens: 32,
        temperature: Some(0.0),
        stop: vec!["\n".into()],
        ..FimRequest::default()
    };
    let search = SearchRequest {
        query: "arbitrate".into(),
        count: 5,
    };
    let tts = TtsRequest {
        text: "测试".into(),
        voice_id: TTS_VOICE_STELLA.into(),
        format: TTS_AUDIO_WAV.into(),
    };

    for _ in 0..2 {
        make_client().chat(&chat_req, &mut cancel).await.unwrap();
    }
    for _ in 0..2 {
        let mut events = make_client()
            .chat_stream(&stream_req, cancel.clone())
            .await
            .unwrap();
        while events.recv().await.is_some() {}
    }
    for _ in 0..2 {
        make_client().fim(&fim, &mut cancel).await.unwrap();
    }
    for _ in 0..2 {
        make_client().search(&search, &mut cancel).await.unwrap();
    }
    for _ in 0..2 {
        make_client().tts(&tts, &mut cancel).await.unwrap();
    }

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 10);
    assert_eq!(requests[0].raw_body, GOLDEN_CHAT_NON_STREAM);
    assert_eq!(requests[1].raw_body, GOLDEN_CHAT_NON_STREAM);
    assert_eq!(requests[2].raw_body, GOLDEN_CHAT_STREAM);
    assert_eq!(requests[3].raw_body, GOLDEN_CHAT_STREAM);
    assert_eq!(requests[4].raw_body, GOLDEN_FIM);
    assert_eq!(requests[5].raw_body, GOLDEN_FIM);
    assert_eq!(requests[6].raw_body, GOLDEN_SEARCH);
    assert_eq!(requests[7].raw_body, GOLDEN_SEARCH);
    assert_eq!(requests[8].raw_body, GOLDEN_TTS.as_bytes());
    assert_eq!(requests[9].raw_body, GOLDEN_TTS.as_bytes());
}
