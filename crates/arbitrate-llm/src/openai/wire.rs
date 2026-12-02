use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::{ChatRequest, Message, ToolCall, ToolDef, TurnDone};

pub(super) fn encode(request: &ChatRequest) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&RequestBody {
        model: &request.model,
        messages: request.messages.iter().map(MessageBody::from).collect(),
        max_tokens: (request.max_tokens != 0).then_some(request.max_tokens),
        tools: (!request.tools.is_empty())
            .then(|| request.tools.iter().map(ToolBody::from).collect()),
        stream: true,
        stream_options: StreamOptions {
            include_usage: true,
        },
    })
}

#[derive(Serialize)]
struct RequestBody<'a> {
    model: &'a str,
    messages: Vec<MessageBody<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<ToolBody<'a>>>,
    stream: bool,
    stream_options: StreamOptions,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct MessageBody<'a> {
    role: &'a str,
    content: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<ToolCallBody<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
}

impl<'a> From<&'a Message> for MessageBody<'a> {
    fn from(message: &'a Message) -> Self {
        let has_tool_calls = message.role == "assistant" && !message.tool_calls.is_empty();
        let is_tool_result = message.role == "tool";
        Self {
            role: &message.role,
            content: (!has_tool_calls).then_some(message.content.as_str()),
            tool_calls: has_tool_calls.then(|| {
                message
                    .tool_calls
                    .iter()
                    .map(|call| ToolCallBody {
                        id: &call.id,
                        kind: "function",
                        function: FunctionCallBody {
                            name: &call.name,
                            arguments: &call.arguments,
                        },
                    })
                    .collect()
            }),
            tool_call_id: (is_tool_result && !message.tool_call_id.is_empty())
                .then_some(message.tool_call_id.as_str()),
            name: (is_tool_result && !message.tool_name.is_empty())
                .then_some(message.tool_name.as_str()),
        }
    }
}

#[derive(Serialize)]
struct ToolCallBody<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    function: FunctionCallBody<'a>,
}

#[derive(Serialize)]
struct FunctionCallBody<'a> {
    name: &'a str,
    arguments: &'a str,
}

#[derive(Serialize)]
struct ToolBody<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    function: FunctionDefBody<'a>,
}

impl<'a> From<&'a ToolDef> for ToolBody<'a> {
    fn from(tool: &'a ToolDef) -> Self {
        Self {
            kind: "function",
            function: FunctionDefBody {
                name: &tool.name,
                description: &tool.description,
                parameters: &tool.schema,
            },
        }
    }
}

#[derive(Serialize)]
struct FunctionDefBody<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a Value,
}

// Serde's derived struct deserializer also accepts sequences. The wire
// protocol requires objects, so pass only a map to the derived deserializer.
struct WireObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for WireObject<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = WireObject<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(WireObject)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

#[derive(Deserialize)]
struct Chunk {
    choices: Option<Vec<WireObject<Choice>>>,
    usage: Option<WireObject<Usage>>,
}

#[derive(Deserialize)]
struct Choice {
    delta: Option<WireObject<Delta>>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
    tool_calls: Option<Vec<WireObject<ToolDelta>>>,
}

#[derive(Deserialize)]
struct ToolDelta {
    index: Option<i64>,
    id: Option<String>,
    function: Option<WireObject<FunctionDelta>>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Default, Deserialize)]
struct Usage {
    prompt_tokens: Option<i64>,
    completion_tokens: Option<i64>,
    prompt_tokens_details: Option<WireObject<PromptTokensDetails>>,
}

#[derive(Deserialize)]
struct PromptTokensDetails {
    cached_tokens: Option<i64>,
}

#[derive(Default)]
pub(super) struct State {
    tool_calls: BTreeMap<i64, ToolCall>,
    finish_reason: String,
    usage: Usage,
}

impl State {
    pub(super) fn ingest(&mut self, payload: &str) -> Result<Vec<String>, serde_json::Error> {
        let mut text = Vec::new();
        let Some(WireObject(chunk)) = serde_json::from_str::<Option<WireObject<Chunk>>>(payload)?
        else {
            return Ok(text);
        };

        for WireObject(choice) in chunk.choices.unwrap_or_default() {
            if let Some(WireObject(delta)) = choice.delta {
                if let Some(content) = delta.content.filter(|content| !content.is_empty()) {
                    text.push(content);
                }
                for WireObject(tool) in delta.tool_calls.unwrap_or_default() {
                    self.accumulate_tool_call(tool);
                }
            }
            if let Some(reason) = choice.finish_reason.filter(|reason| !reason.is_empty()) {
                self.finish_reason = reason;
            }
        }
        if let Some(WireObject(usage)) = chunk.usage {
            self.usage = usage;
        }
        Ok(text)
    }

    fn accumulate_tool_call(&mut self, delta: ToolDelta) {
        let call = self
            .tool_calls
            .entry(delta.index.unwrap_or_default())
            .or_insert_with(|| ToolCall {
                id: String::new(),
                name: String::new(),
                arguments: String::new(),
            });
        if let Some(id) = delta.id.filter(|id| !id.is_empty()) {
            call.id = id;
        }
        if let Some(WireObject(function)) = delta.function {
            if let Some(name) = function.name.filter(|name| !name.is_empty()) {
                call.name = name;
            }
            if let Some(arguments) = function.arguments {
                call.arguments.push_str(&arguments);
            }
        }
    }

    pub(super) fn finish(mut self) -> (Vec<ToolCall>, TurnDone) {
        let mut calls = Vec::new();
        for index in 0.. {
            let Some(call) = self.tool_calls.remove(&index) else {
                break;
            };
            calls.push(call);
        }
        let done = TurnDone {
            finish_reason: self.finish_reason,
            input_tokens: self.usage.prompt_tokens.unwrap_or_default(),
            output_tokens: self.usage.completion_tokens.unwrap_or_default(),
            cached_input_tokens: self
                .usage
                .prompt_tokens_details
                .and_then(|WireObject(details)| details.cached_tokens)
                .unwrap_or_default(),
        };
        (calls, done)
    }
}

#[cfg(test)]
mod tests {
    use super::State;

    #[test]
    fn rejects_arrays_and_null_collection_entries_in_object_positions() {
        for payload in [
            "[]",
            r#"{"choices":[[]]}"#,
            r#"{"choices":[null]}"#,
            r#"{"choices":[{"delta":[]}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[[]]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[null]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"function":[]}]}}]}"#,
            r#"{"usage":[]}"#,
            r#"{"usage":{"prompt_tokens_details":[]}}"#,
        ] {
            assert!(State::default().ingest(payload).is_err(), "{payload}");
        }
    }

    #[test]
    fn accepts_null_optional_fields_and_defaults_missing_tool_index_to_zero() {
        let mut state = State::default();
        assert!(state.ingest("null").unwrap().is_empty());
        assert!(
            state
                .ingest(r#"{"choices":null,"usage":null,"unknown":[null]}"#)
                .unwrap()
                .is_empty()
        );
        assert!(
            state
                .ingest(r#"{"choices":[{"delta":{"content":null,"tool_calls":[{"id":"call"}]}}]}"#,)
                .unwrap()
                .is_empty()
        );
        assert!(
            state
                .ingest(
                    r#"{"choices":[{"delta":{"tool_calls":[{"index":null,"function":{"name":"lookup"}}]}}]}"#,
                )
                .unwrap()
                .is_empty()
        );

        let (calls, _) = state.finish();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call");
        assert_eq!(calls[0].name, "lookup");
    }
}
