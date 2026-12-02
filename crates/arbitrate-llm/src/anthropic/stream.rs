use std::collections::HashMap;

use serde::Deserialize;

use crate::sse::{self, Decoder, WireObject};
use crate::{Event, ProviderError, ToolCall, TurnDone};

#[derive(Deserialize)]
struct Frame {
    #[serde(rename = "type")]
    kind: Option<String>,
    message: Option<WireObject<StartedMessage>>,
    index: Option<i64>,
    content_block: Option<WireObject<ContentBlock>>,
    delta: Option<WireObject<Delta>>,
    usage: Option<WireObject<DeltaUsage>>,
}

#[derive(Deserialize)]
struct StartedMessage {
    usage: Option<WireObject<Usage>>,
}

#[derive(Deserialize)]
struct Usage {
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
}

#[derive(Deserialize)]
struct DeltaUsage {
    output_tokens: Option<i64>,
}

#[derive(Deserialize)]
struct ContentBlock {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
    partial_json: Option<String>,
    stop_reason: Option<String>,
}

#[derive(Default)]
pub(super) struct AnthropicDecoder {
    tools: HashMap<i64, ToolCall>,
    input_tokens: i64,
    output_tokens: i64,
    finish_reason: String,
    finished: bool,
}

impl Decoder for AnthropicDecoder {
    fn ingest(&mut self, payload: &str) -> Result<Vec<Event>, ProviderError> {
        let frame: Option<WireObject<Frame>> =
            serde_json::from_str(payload).map_err(|error| sse::decode_error("Anthropic", error))?;
        let Some(WireObject(frame)) = frame else {
            return Ok(Vec::new());
        };
        let index = frame.index.unwrap_or_default();
        let event = match frame.kind.as_deref() {
            Some("message_start") => {
                if let Some(WireObject(message)) = frame.message {
                    let usage = message.usage.map(|usage| usage.0);
                    self.input_tokens = usage
                        .as_ref()
                        .and_then(|usage| usage.input_tokens)
                        .unwrap_or_default();
                    self.output_tokens = usage
                        .and_then(|usage| usage.output_tokens)
                        .unwrap_or_default();
                }
                None
            }
            Some("content_block_start") => {
                if let Some(WireObject(block)) = frame.content_block
                    && block.kind.as_deref() == Some("tool_use")
                {
                    self.tools.insert(
                        index,
                        ToolCall {
                            id: block.id.unwrap_or_default(),
                            name: block.name.unwrap_or_default(),
                            arguments: String::new(),
                        },
                    );
                }
                None
            }
            Some("content_block_delta") => {
                frame
                    .delta
                    .and_then(|WireObject(delta)| match delta.kind.as_deref() {
                        Some("text_delta") => {
                            Some(Event::TextDelta(delta.text.unwrap_or_default()))
                        }
                        Some("input_json_delta") => {
                            if let Some(call) = self.tools.get_mut(&index)
                                && let Some(fragment) = delta.partial_json
                            {
                                call.arguments.push_str(&fragment);
                            }
                            None
                        }
                        _ => None,
                    })
            }
            Some("content_block_stop") => self.tools.remove(&index).map(Event::ToolCallDone),
            Some("message_delta") => {
                if let Some(reason) = frame
                    .delta
                    .and_then(|delta| delta.0.stop_reason)
                    .filter(|value| !value.is_empty())
                {
                    self.finish_reason = reason;
                }
                if let Some(WireObject(usage)) = frame.usage {
                    self.output_tokens = usage.output_tokens.unwrap_or_default();
                }
                None
            }
            Some("message_stop") => {
                self.finished = true;
                None
            }
            Some("error") => {
                return Err(ProviderError::InvalidStream(
                    "Anthropic stream returned error event",
                ));
            }
            _ => None,
        };
        Ok(event.into_iter().collect())
    }

    fn is_finished(&self) -> bool {
        self.finished
    }

    fn finish(self) -> Option<(Vec<Event>, TurnDone)> {
        self.finished.then_some((
            Vec::new(),
            TurnDone {
                finish_reason: self.finish_reason,
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                cached_input_tokens: 0,
            },
        ))
    }
}
