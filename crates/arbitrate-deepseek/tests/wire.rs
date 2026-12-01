#[path = "../../../tests/support/provider_messages.rs"]
mod provider_messages;

use arbitrate_core::types::{FilePart, ImagePart, Message, ToolCall, Usage};
use arbitrate_deepseek::wire::*;
use serde_json::{Value, json};

#[test]
fn minimal_request_has_stable_wire_shape() {
    let mut input = ChatRequest {
        model: MODEL_V41_FLASH.into(),
        messages: vec![Message {
            role: "user".into(),
            content: "hi".into(),
            ..Message::default()
        }],
        ..ChatRequest::default()
    };
    let expected = br#"{"model":"deepseek-flash","messages":[{"role":"user","content":"hi"}]}"#;
    assert_eq!(encode_chat(&input).unwrap(), expected);
    assert_eq!(encode_chat(&input).unwrap(), expected);
    input.messages[0].content.clear();
    assert_eq!(
        encode_chat(&input).unwrap(),
        br#"{"model":"deepseek-flash","messages":[{"role":"user"}]}"#
    );
    input.messages.clear();
    assert_eq!(
        encode_chat(&input).unwrap(),
        br#"{"model":"deepseek-flash","messages":[]}"#
    );
}

#[test]
fn request_preserves_explicit_parameters_and_wire_field_names() {
    let input = ChatRequest {
        model: MODEL_V41_FLASH.into(),
        stream: true,
        temperature: Some(0.0),
        top_p: Some(0.4),
        max_tokens: 32,
        tools: vec![Tool {
            kind: "function".into(),
            function: ToolFunction {
                name: "lookup".into(),
                description: "Look up an item".into(),
                parameters: Some(json!({"type":"object"})),
            },
        }],
        tool_choice: Some(json!({"type":"function","function":{"name":"lookup"}})),
        response_format: Some(ResponseFormat {
            kind: "json_object".into(),
        }),
        stream_options: Some(StreamOptions {
            include_usage: false,
        }),
        thinking: Some(ThinkingMode {
            kind: "enabled".into(),
        }),
        reasoning_effort: "high".into(),
        safety_check: Some(SafetyCheck {
            level: SAFETY_CHECK_HIGH.into(),
        }),
        ..ChatRequest::default()
    };
    let wire: Value = serde_json::from_slice(&encode_chat(&input).unwrap()).unwrap();
    assert_eq!(
        wire,
        json!({
            "model":"deepseek-flash","messages":[], "stream":true,"temperature":0.0,"top_p":0.4,"max_tokens":32,
            "tools":[{"type":"function","function":{"name":"lookup","description":"Look up an item","parameters":{"type":"object"}}}],
            "tool_choice":{"type":"function","function":{"name":"lookup"}},
            "response_format":{"type":"json_object"},"stream_options":{"include_usage":false},
            "thinking":{"type":"enabled"},"reasoning_effort":"high","safety_check":{"level":"high"}
        })
    );
}

#[test]
fn history_tools_omit_stream_indexes_and_predictions() {
    let mut input = ChatRequest {
        messages: provider_messages::sample_turn(),
        ..ChatRequest::default()
    };
    input.messages[0].images.clear();
    input.messages[0].files.clear();
    let assistant = &mut input.messages[1];
    assistant.tool_calls[0].index = Some(0);
    assistant.tool_calls.push(ToolCall {
        index: Some(1),
        id: "call-2".into(),
        ..assistant.tool_calls[0].clone()
    });
    let original = input.messages.clone();
    let wire: Value = serde_json::from_slice(&encode_chat(&input).unwrap()).unwrap();
    let messages = wire["messages"].as_array().unwrap();
    assert_eq!(
        messages[1],
        json!({
            "role":"assistant","reasoning_content":"inspect the document","tool_calls":[
                {"id":"call-1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}},
                {"id":"call-2","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}}
            ]
        })
    );
    assert_eq!(
        messages[2],
        json!({"role":"tool","content":"document text","name":"read_file","tool_call_id":"call-1"})
    );
    assert_eq!(input.messages, original);
}

#[test]
fn rejects_unresolved_attachments_and_non_finite_fields_locally() {
    let original = provider_messages::sample_turn();
    let request = ChatRequest {
        messages: original.clone(),
        ..ChatRequest::default()
    };
    let error = encode_chat(&request).unwrap_err();
    assert!(matches!(&error, EncodeError::MissingImageUrl { asset } if asset == "one.png"));
    assert!(error.to_string().contains("one.png"));
    assert!(error.to_string().contains("resolve_images"));
    assert_eq!(request.messages, original);
    let mut request = request;
    request.messages[0].images.clear();
    let error = encode_chat(&request).unwrap_err();
    assert!(matches!(&error, EncodeError::MissingFileId { asset } if asset == "doc.pdf"));
    assert!(error.to_string().contains("doc.pdf"));
    assert!(error.to_string().contains("resolve_files"));
    let request = ChatRequest {
        top_p: Some(f64::NAN),
        ..ChatRequest::default()
    };
    assert!(matches!(
        encode_chat(&request),
        Err(EncodeError::NonFinite("top_p"))
    ));
    let request = ChatRequest {
        temperature: Some(f64::INFINITY),
        ..ChatRequest::default()
    };
    assert!(matches!(
        encode_chat(&request),
        Err(EncodeError::NonFinite("temperature"))
    ));
}

#[test]
fn decodes_response_with_shared_domain_shape_and_cache_usage() {
    let mut expected = provider_messages::sample_response();
    expected.choices[1].message.predicted_next.clear();
    expected.choices[1].message.tool_calls[0].index = Some(0);
    let response = decode_chat(br#"{
        "id":"test-chat-1","object":"chat.completion","created":1700000000,"model":"deepseek-flash",
        "choices":[
            {"index":0,"message":{"role":"assistant","content":"done"},"finish_reason":"stop"},
            {"index":1,"message":{"role":"assistant","content":null,"reasoning_content":"inspect the document",
              "tool_calls":[{"index":0,"id":"call-1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}}]},
              "finish_reason":"tool_calls"}
        ],
        "usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13,"prompt_cache_hit_tokens":8,"prompt_cache_miss_tokens":2}
    }"#).unwrap();
    assert_eq!(response, expected);
    assert_eq!(format_hit_ratio(&response.usage), "80.0%");
}

#[test]
fn defaults_optional_response_fields_and_rejects_invalid_types() {
    for raw in [b"{}".as_slice(), br#"{"usage":null}"#] {
        assert_eq!(decode_chat(raw).unwrap().usage, Usage::default());
    }
    let response = decode_chat(
        br#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"demo"}}]}}],
        "usage":{"prompt_tokens":4}}"#,
    )
    .unwrap();
    assert_eq!(
        response.usage,
        Usage {
            prompt_tokens: 4,
            ..Usage::default()
        }
    );
    assert_eq!(response.choices[0].message.tool_calls[0].index, None);
    for invalid in [
        b"{".as_slice(),
        b"[]",
        b"null",
        br#"{"usage":{"prompt_tokens":"4"}}"#,
        br#"{"usage":[4,0,4,0,0]}"#,
        br#"{"choices":[[0,{"content":"text"},"stop"]]}"#,
        br#"{"choices":[{"message":["assistant","text",null,null,null,null]}]}"#,
        br#"{"choices":[{"message":{"content":9}}]}"#,
        br#"{"choices":[{"message":{"content":{}}}]}"#,
    ] {
        assert!(decode_chat(invalid).is_err(), "{:?}", invalid);
    }
}

#[test]
fn only_the_current_flash_id_enables_thinking() {
    assert!(should_enable_thinking(MODEL_V41_FLASH));
    for model in [
        "",
        "deepseek-v4-pro",
        "deepseek-v4.1-flash",
        "DEEPSEEK-FLASH",
        "deepseek-flash-latest",
    ] {
        assert!(!should_enable_thinking(model), "{model}");
    }
}

#[test]
fn mixed_attachments_use_ordered_wire_content_only() {
    let request = ChatRequest {
        messages: vec![Message {
            role: "user".into(),
            content: "描述".into(),
            images: vec![
                ImagePart {
                    asset: "local.png".into(),
                    url: "data:image/png;base64,AA==".into(),
                },
                ImagePart {
                    url: "https://example.invalid/image.png".into(),
                    ..Default::default()
                },
            ],
            files: vec![FilePart {
                asset: "local.pdf".into(),
                file_id: "file-1".into(),
                expires_at: 42,
                purpose: "user_data".into(),
            }],
            predicted_next: "local prediction".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert_eq!(
        encode_chat(&request).unwrap(),
        r#"{"model":"","messages":[{"role":"user","content":[{"type":"text","text":"描述"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}},{"type":"image_url","image_url":{"url":"https://example.invalid/image.png"}},{"type":"file","file_id":"file-1"}]}]}"#.as_bytes(),
    );
    let mut attachment_only = request.clone();
    attachment_only.messages[0].content.clear();
    let wire: Value = serde_json::from_slice(&encode_chat(&attachment_only).unwrap()).unwrap();
    assert_eq!(wire["messages"][0]["content"].as_array().unwrap().len(), 3);
    assert_eq!(wire["messages"][0]["content"][0]["type"], "image_url");
}

#[test]
fn decodes_content_parts_without_session_metadata() {
    let response = decode_chat(
        r#"{"choices":[{"message":{
        "content":[{"type":"text","text":"甲"},{"type":"file","file_id":"file-1"},
            {"type":"image_url","image_url":{"url":"https://example.invalid/image"}},
            {"type":"unknown","text":{"nested":true},"image_url":[42],"file_id":false},
            {"text":["ignored"]},{"type":null},{"type":"text","text":"乙"},
            {"type":"image_url","image_url":{"url":""}},{"type":"image_url"},
            {"type":"file","file_id":""},{"type":"file"}],
        "images":[{"asset":"unused"}],"files":[{"asset":"unused"}],"predicted_next":"unused"
    }}]}"#
            .as_bytes(),
    )
    .unwrap();
    let message = &response.choices[0].message;
    assert_eq!(message.content, "甲乙");
    assert_eq!(
        message.images,
        [ImagePart {
            url: "https://example.invalid/image".into(),
            ..Default::default()
        }]
    );
    assert_eq!(
        message.files,
        [FilePart {
            file_id: "file-1".into(),
            ..Default::default()
        }]
    );
    assert!(message.predicted_next.is_empty());

    for raw in [
        br#"{"choices":[{"message":{"content":[["text","positional"]]}}]}"#.as_slice(),
        br#"{"choices":[{"message":{"content":[{"type":"image_url","image_url":["positional"]}]}}]}"#,
        br#"{"choices":[{"message":{"content":[{"type":"text","text":42}]}}]}"#,
        br#"{"choices":[{"message":{"content":[{"type":"file","file_id":false}]}}]}"#,
    ] {
        assert!(decode_chat(raw).is_err(), "{raw:?}");
    }
}

#[test]
fn decodes_string_and_empty_content_forms() {
    for (raw, expected) in [
        (r#"{"choices":[{"message":{"content":"甲乙"}}]}"#, "甲乙"),
        (r#"{"choices":[{"message":{"content":null}}]}"#, ""),
        (r#"{"choices":[{"message":{}}]}"#, ""),
        (r#"{"choices":[{"message":{"content":[]}}]}"#, ""),
    ] {
        let response = decode_chat(raw.as_bytes()).unwrap();
        assert_eq!(response.choices[0].message.content, expected, "{raw}");
        assert!(response.choices[0].message.images.is_empty(), "{raw}");
        assert!(response.choices[0].message.files.is_empty(), "{raw}");
    }
}
