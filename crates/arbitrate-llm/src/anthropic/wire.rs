use serde::Serialize;
use serde_json::{Value, value::RawValue};

use crate::{ChatRequest, Message};

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    max_tokens: i64,
    #[serde(skip_serializing_if = "str::is_empty")]
    system: &'a str,
    messages: Vec<WireMessage<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<Tool<'a>>,
    stream: bool,
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'a str,
    content: Content<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Content<'a> {
    Text(&'a str),
    Blocks(Vec<Block<'a>>),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Block<'a> {
    Text {
        text: &'a str,
    },
    ToolUse {
        #[serde(skip_serializing_if = "str::is_empty")]
        id: &'a str,
        #[serde(skip_serializing_if = "str::is_empty")]
        name: &'a str,
        input: &'a RawValue,
    },
    ToolResult {
        #[serde(skip_serializing_if = "str::is_empty")]
        tool_use_id: &'a str,
        #[serde(skip_serializing_if = "str::is_empty")]
        content: &'a str,
    },
}

#[derive(Serialize)]
struct Tool<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a Value,
}

pub(super) fn encode(request: &ChatRequest) -> Result<Vec<u8>, serde_json::Error> {
    let (system, history) = match request.messages.split_first() {
        Some((first, rest)) if first.role == "system" => (first.content.as_str(), rest),
        _ => ("", request.messages.as_slice()),
    };
    let mut messages = Vec::new();
    let mut history = history.iter().peekable();
    while let Some(message) = history.next() {
        match message.role.as_str() {
            "tool" => {
                let mut blocks = vec![tool_result(message)];
                while let Some(result) = history.next_if(|message| message.role == "tool") {
                    blocks.push(tool_result(result));
                }
                messages.push(WireMessage {
                    role: "user",
                    content: Content::Blocks(blocks),
                });
            }
            "assistant" if !message.tool_calls.is_empty() => {
                let mut blocks = Vec::new();
                if !message.content.is_empty() {
                    blocks.push(Block::Text {
                        text: &message.content,
                    });
                }
                for call in &message.tool_calls {
                    let arguments = if call.arguments.is_empty() {
                        "{}"
                    } else {
                        call.arguments.as_str()
                    };
                    let input = serde_json::from_str::<&RawValue>(arguments)?;
                    blocks.push(Block::ToolUse {
                        id: &call.id,
                        name: &call.name,
                        input,
                    });
                }
                messages.push(WireMessage {
                    role: "assistant",
                    content: Content::Blocks(blocks),
                });
            }
            role => messages.push(WireMessage {
                role,
                content: Content::Text(&message.content),
            }),
        }
    }

    let tools = request
        .tools
        .iter()
        .map(|tool| Tool {
            name: &tool.name,
            description: &tool.description,
            input_schema: &tool.schema,
        })
        .collect();

    serde_json::to_vec(&Request {
        model: &request.model,
        max_tokens: request.max_tokens,
        system,
        messages,
        tools,
        stream: true,
    })
}

fn tool_result(message: &Message) -> Block<'_> {
    Block::ToolResult {
        tool_use_id: &message.tool_call_id,
        content: &message.content,
    }
}
