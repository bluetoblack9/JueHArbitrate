#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::time::Duration;

use arbitrate_llm::transport::TransportClient;
use arbitrate_llm::{
    AnthropicProvider, ChatRequest, CompatibleProvider, GeminiProvider, Message, OpenAiProvider,
    Provider, ToolCall, ToolDef,
};
use mock_http::{MockHttp, Recorded, Reply};
use reqwest::{Url, header::HeaderMap};
use serde_json::json;
use tokio::sync::watch;

const GOLDEN_OPENAI: &[u8] = br#"{"model":"fixture-model","messages":[{"role":"system","content":"System instruction."},{"role":"user","content":"Inspect item."},{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"id\":9007199254740993,\"q\":\"rust\"}"}}]},{"role":"tool","content":"result-1","tool_call_id":"call_1","name":"lookup"}],"max_tokens":1024,"tools":[{"type":"function","function":{"name":"lookup","description":"Look up an item","parameters":{"properties":{"id":{"type":"integer"},"q":{"type":"string"}},"required":["id","q"],"type":"object"}}}],"stream":true,"stream_options":{"include_usage":true}}"#;

const GOLDEN_ANTHROPIC: &[u8] = br#"{"model":"fixture-model","max_tokens":1024,"system":"System instruction.","messages":[{"role":"user","content":"Inspect item."},{"role":"assistant","content":[{"type":"tool_use","id":"call_1","name":"lookup","input":{"id":9007199254740993,"q":"rust"}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"call_1","content":"result-1"}]}],"tools":[{"name":"lookup","description":"Look up an item","input_schema":{"properties":{"id":{"type":"integer"},"q":{"type":"string"}},"required":["id","q"],"type":"object"}}],"stream":true}"#;

const GOLDEN_GEMINI: &[u8] = br#"{"contents":[{"parts":[{"text":"Inspect item."}],"role":"user"},{"parts":[{"functionCall":{"args":{"id":9007199254740993,"q":"rust"},"name":"lookup"}}],"role":"model"},{"parts":[{"functionResponse":{"name":"lookup","response":{"content":"result-1"}}}],"role":"user"}],"generationConfig":{"maxOutputTokens":1024},"systemInstruction":{"parts":[{"text":"System instruction."}]},"tools":[{"functionDeclarations":[{"description":"Look up an item","name":"lookup","parameters":{"properties":{"id":{"type":"integer"},"q":{"type":"string"}},"required":["id","q"],"type":"object"}}]}]}"#;

fn sample_request(session_id: &str) -> ChatRequest {
    ChatRequest {
        model: "fixture-model".into(),
        messages: vec![
            Message {
                role: "system".into(),
                content: "System instruction.".into(),
                tool_calls: Vec::new(),
                tool_call_id: String::new(),
                tool_name: String::new(),
            },
            Message {
                role: "user".into(),
                content: "Inspect item.".into(),
                tool_calls: Vec::new(),
                tool_call_id: String::new(),
                tool_name: String::new(),
            },
            Message {
                role: "assistant".into(),
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call_1".into(),
                    name: "lookup".into(),
                    arguments: r#"{"id":9007199254740993,"q":"rust"}"#.into(),
                }],
                tool_call_id: String::new(),
                tool_name: String::new(),
            },
            Message {
                role: "tool".into(),
                content: "result-1".into(),
                tool_calls: Vec::new(),
                tool_call_id: "call_1".into(),
                tool_name: "lookup".into(),
            },
        ],
        tools: vec![ToolDef {
            name: "lookup".into(),
            description: "Look up an item".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "integer"},
                    "q": {"type": "string"}
                },
                "required": ["id", "q"]
            }),
        }],
        max_tokens: 1024,
        session_id: session_id.into(),
    }
}

fn header_values<'a>(request: &'a Recorded, name: &str) -> Vec<&'a [u8]> {
    request
        .headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_slice())
        .collect()
}

async fn drain(provider: &dyn Provider, request: &ChatRequest) {
    let (_tx, cancel) = watch::channel(false);
    let mut events = provider.chat_stream(request, cancel).await.unwrap();
    while events.recv().await.is_some() {}
}

#[tokio::test]
async fn all_four_llm_providers_match_golden_bytes_and_session_header_rules() {
    let with_session = sample_request("sess-fixed");
    let without_session = sample_request("");
    let sse_ok = || Reply::Sse {
        chunks: vec!["data: [DONE]\n\n".into()],
        delay_ms: 0,
    };

    // 1. OpenAI (with session + without session across fresh instances)
    let openai_body = {
        let server = MockHttp::start(vec![sse_ok(), sse_ok()]);
        let url = Url::parse(&format!("http://{}/v1/chat/completions", server.addr)).unwrap();
        for req in [&with_session, &without_session] {
            let client = TransportClient::new(HeaderMap::new(), false).unwrap();
            let provider = OpenAiProvider::with_options(
                "key".into(),
                url.clone(),
                client,
                Duration::from_secs(5),
            )
            .unwrap();
            drain(&provider, req).await;
        }
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, GOLDEN_OPENAI);
        assert_eq!(requests[1].raw_body, GOLDEN_OPENAI);
        assert_eq!(
            header_values(&requests[0], "x-opencode-session"),
            [b"sess-fixed".as_slice()]
        );
        assert!(header_values(&requests[1], "x-opencode-session").is_empty());
        requests[0].raw_body.clone()
    };

    // 2. Compatible (must match OpenAI wire byte-for-byte in both session states)
    {
        let server = MockHttp::start(vec![sse_ok(), sse_ok()]);
        let url = Url::parse(&format!(
            "http://{}/inference/go/openai/v1/chat/completions",
            server.addr
        ))
        .unwrap();
        for req in [&with_session, &without_session] {
            let client = TransportClient::new(HeaderMap::new(), false).unwrap();
            let inner = OpenAiProvider::with_options(
                "key".into(),
                url.clone(),
                client,
                Duration::from_secs(5),
            )
            .unwrap();
            let provider = CompatibleProvider::new("opencode".into(), inner);
            drain(&provider, req).await;
        }
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, openai_body);
        assert_eq!(requests[1].raw_body, openai_body);
        assert_eq!(
            header_values(&requests[0], "x-opencode-session"),
            [b"sess-fixed".as_slice()]
        );
        assert!(header_values(&requests[1], "x-opencode-session").is_empty());
    }

    // 3. Anthropic (ignores session_id and matches golden bytes)
    {
        let anthropic_ok = || Reply::Sse {
            chunks: vec![r#"data: {"type":"message_stop"}"#.to_owned() + "\n\n"],
            delay_ms: 0,
        };
        let server = MockHttp::start(vec![anthropic_ok(), anthropic_ok()]);
        let base = format!("http://{}", server.addr);
        for req in [&with_session, &without_session] {
            let provider = AnthropicProvider::new(&base, "key", false).unwrap();
            drain(&provider, req).await;
        }
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, GOLDEN_ANTHROPIC);
        assert_eq!(requests[1].raw_body, GOLDEN_ANTHROPIC);
        assert!(header_values(&requests[0], "x-opencode-session").is_empty());
        assert!(header_values(&requests[1], "x-opencode-session").is_empty());
    }

    // 4. Gemini (ignores session_id and matches golden bytes)
    {
        let gemini_ok = || Reply::Sse {
            chunks: vec![r#"data: {"candidates":[{"finishReason":"STOP"}]}"#.to_owned() + "\n\n"],
            delay_ms: 0,
        };
        let server = MockHttp::start(vec![gemini_ok(), gemini_ok()]);
        let base = format!("http://{}", server.addr);
        for req in [&with_session, &without_session] {
            let provider = GeminiProvider::new(&base, "key", false).unwrap();
            drain(&provider, req).await;
        }
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, GOLDEN_GEMINI);
        assert_eq!(requests[1].raw_body, GOLDEN_GEMINI);
        assert!(header_values(&requests[0], "x-opencode-session").is_empty());
        assert!(header_values(&requests[1], "x-opencode-session").is_empty());
    }
}
