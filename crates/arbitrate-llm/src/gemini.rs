use reqwest::{Url, header::HeaderMap};
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use crate::sse::{self, WireObject};
use crate::transport::{DEFAULT_REQUEST_TIMEOUT, Transport, TransportClient};
use crate::{ChatRequest, Event, Provider, ProviderError, ProviderFuture, ToolCall, TurnDone};

pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";

pub struct GeminiProvider {
    transport: Transport,
    api_key: String,
}

impl GeminiProvider {
    pub fn new(
        base_url: &str,
        api_key: &str,
        use_system_proxy: bool,
    ) -> Result<Self, ProviderError> {
        let invalid_base = || ProviderError::RequestConfig("invalid Gemini base URL".into());
        let base = Url::parse(base_url).map_err(|_| invalid_base())?;
        if !matches!(base.scheme(), "http" | "https")
            || !base.has_host()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(invalid_base());
        }
        let client = TransportClient::new(HeaderMap::new(), use_system_proxy)
            .map_err(ProviderError::transport)?;
        Ok(Self {
            transport: Transport::new(client, base, DEFAULT_REQUEST_TIMEOUT),
            api_key: api_key.into(),
        })
    }
}

fn encode(request: &ChatRequest) -> Result<Vec<u8>, ProviderError> {
    let mut systems = Vec::new();
    let mut contents = Vec::new();
    for message in &request.messages {
        let text_part = || {
            if message.content.is_empty() {
                json!({})
            } else {
                json!({"text": message.content})
            }
        };
        match message.role.as_str() {
            "system" => systems.push(text_part()),
            "tool" => contents.push(json!({"role": "user", "parts": [{
                "functionResponse": {
                    "name": message.tool_name,
                    "response": {"content": message.content}
                }
            }]})),
            "assistant" => {
                let mut parts = Vec::new();
                if !message.content.is_empty() {
                    parts.push(text_part());
                }
                for call in &message.tool_calls {
                    let args = serde_json::from_str::<Map<String, Value>>(&call.arguments)
                        .unwrap_or_default();
                    parts.push(json!({"functionCall": {"name": call.name, "args": args}}));
                }
                if parts.is_empty() {
                    parts.push(json!({"text": ""}));
                }
                contents.push(json!({"role": "model", "parts": parts}));
            }
            _ => contents.push(json!({"role": "user", "parts": [text_part()]})),
        }
    }

    let mut body = json!({"contents": (!contents.is_empty()).then_some(contents)});
    if !systems.is_empty() {
        body["systemInstruction"] = json!({"parts": systems});
    }
    if !request.tools.is_empty() {
        let declarations: Vec<_> = request
            .tools
            .iter()
            .map(|tool| {
                let mut declaration = json!({"name": tool.name, "parameters": tool.schema});
                if !tool.description.is_empty() {
                    declaration["description"] = json!(tool.description);
                }
                declaration
            })
            .collect();
        body["tools"] = json!([{"functionDeclarations": declarations}]);
    }
    if request.max_tokens > 0 {
        body["generationConfig"] = json!({"maxOutputTokens": request.max_tokens});
    }
    serde_json::to_vec(&body).map_err(ProviderError::Encode)
}

fn target_path(model: &str) -> Result<String, ProviderError> {
    use std::fmt::Write;

    if model.is_empty()
        || model.trim() != model
        || model.contains(['/', '\\'])
        || model.chars().any(char::is_control)
    {
        return Err(ProviderError::RequestConfig(
            "invalid Gemini model ID".into(),
        ));
    }

    let mut path = String::from("v1beta/models/");
    for byte in model.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            path.push(char::from(byte));
        } else {
            write!(path, "%{byte:02X}").expect("writing into String cannot fail");
        }
    }
    path.push_str(":streamGenerateContent");
    Ok(path)
}

impl Provider for GeminiProvider {
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        Box::pin(async move {
            if *cancel.borrow() || cancel.has_changed().is_err() {
                return Err(ProviderError::Cancelled);
            }
            let builder = self
                .transport
                .request(reqwest::Method::POST, &target_path(&request.model)?)
                .map_err(ProviderError::RequestConfig)?
                .query(&[("key", self.api_key.as_str()), ("alt", "sse")])
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(encode(request)?);
            sse::open(builder, cancel, GeminiDecoder::default()).await
        })
    }

    fn name(&self) -> &str {
        "Gemini"
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chunk {
    candidates: Option<Vec<Option<WireObject<Candidate>>>>,
    usage_metadata: Option<WireObject<Usage>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    content: Option<WireObject<Content>>,
    finish_reason: Option<String>,
}

#[derive(serde::Deserialize)]
struct Content {
    parts: Option<Vec<Option<WireObject<Part>>>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Part {
    text: Option<String>,
    function_call: Option<WireObject<FunctionCall>>,
}

#[derive(serde::Deserialize)]
struct FunctionCall {
    name: Option<String>,
    args: Option<Map<String, Value>>,
}

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    prompt_token_count: Option<i64>,
    candidates_token_count: Option<i64>,
}

#[derive(Default)]
struct GeminiDecoder {
    usage: Usage,
    finish_reason: String,
    next_call: usize,
}

fn decode_error(error: serde_json::Error) -> ProviderError {
    let safe = <serde_json::Error as serde::de::Error>::custom(format_args!(
        "invalid Gemini SSE JSON ({:?}) at line {} column {}",
        error.classify(),
        error.line(),
        error.column()
    ));
    ProviderError::Decode(safe)
}

impl sse::Decoder for GeminiDecoder {
    fn ingest(&mut self, payload: &str) -> Result<Vec<Event>, ProviderError> {
        let Some(WireObject(chunk)) =
            serde_json::from_str::<Option<WireObject<Chunk>>>(payload).map_err(decode_error)?
        else {
            return Ok(Vec::new());
        };
        if let Some(WireObject(usage)) = chunk.usage_metadata {
            self.usage = usage;
        }
        let mut events = Vec::new();
        for WireObject(candidate) in chunk.candidates.unwrap_or_default().into_iter().flatten() {
            if let Some(reason) = candidate.finish_reason.filter(|reason| !reason.is_empty()) {
                self.finish_reason = reason;
            }
            let parts = candidate
                .content
                .and_then(|WireObject(content)| content.parts);
            for WireObject(part) in parts.unwrap_or_default().into_iter().flatten() {
                if let Some(WireObject(call)) = part.function_call {
                    let arguments =
                        serde_json::to_string(&call.args).map_err(ProviderError::Encode)?;
                    events.push(Event::ToolCallDone(ToolCall {
                        id: format!("gemini_{}", self.next_call),
                        name: call.name.unwrap_or_default(),
                        arguments,
                    }));
                    self.next_call += 1;
                } else if let Some(text) = part.text.filter(|text| !text.is_empty()) {
                    events.push(Event::TextDelta(text));
                }
            }
        }
        Ok(events)
    }

    fn is_finished(&self) -> bool {
        false
    }

    fn finish(self) -> Option<(Vec<Event>, TurnDone)> {
        let finish_reason = if self.next_call > 0 {
            "tool_calls"
        } else if self.finish_reason == "MAX_TOKENS" {
            "length"
        } else {
            "stop"
        };
        Some((
            Vec::new(),
            TurnDone {
                finish_reason: finish_reason.into(),
                input_tokens: self.usage.prompt_token_count.unwrap_or(0),
                output_tokens: self.usage.candidates_token_count.unwrap_or(0),
                cached_input_tokens: 0,
            },
        ))
    }
}
