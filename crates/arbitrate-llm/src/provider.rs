use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde_json::Value;
use tokio::sync::{mpsc, watch};

pub type ProviderFuture<'a> =
    Pin<Box<dyn Future<Output = Result<mpsc::Receiver<Event>, ProviderError>> + Send + 'a>>;

pub trait Provider: Send + Sync {
    /// Return startup errors directly and report fatal stream errors as the final event.
    /// Anthropic may close silently on clean EOF before its message-stop marker.
    /// Set `cancel` to true or drop its last sender to stop the request.
    /// Dropping the returned receiver stops background reads as well.
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a>;

    fn name(&self) -> &str;
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDef>,
    pub max_tokens: i64,
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub role: String,
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: String,
    pub tool_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

#[derive(Debug)]
pub enum Event {
    TextDelta(String),
    ToolCallDone(ToolCall),
    TurnDone(TurnDone),
    ErrorEvent(ProviderError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnDone {
    pub finish_reason: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// Zero means that the provider supplied no usable cache detail.
    pub cached_input_tokens: i64,
}

#[derive(Debug)]
pub enum ProviderError {
    RequestConfig(String),
    Encode(serde_json::Error),
    Transport(reqwest::Error),
    HttpStatus { status: u16 },
    Decode(serde_json::Error),
    InvalidStream(&'static str),
    Cancelled,
}

impl ProviderError {
    pub fn transport(error: reqwest::Error) -> Self {
        Self::Transport(error.without_url())
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequestConfig(reason) => {
                write!(formatter, "invalid provider configuration: {reason}")
            }
            Self::Encode(error) => write!(formatter, "failed to encode provider request: {error}"),
            Self::Transport(error) => write!(formatter, "provider transport failed: {error}"),
            Self::HttpStatus { status } => {
                write!(formatter, "provider returned HTTP status {status}")
            }
            Self::Decode(error) => write!(formatter, "failed to decode provider response: {error}"),
            Self::InvalidStream(reason) => write!(formatter, "invalid provider stream: {reason}"),
            Self::Cancelled => formatter.write_str("provider request cancelled"),
        }
    }
}

impl Error for ProviderError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Encode(error) | Self::Decode(error) => Some(error),
            Self::Transport(error) => Some(error),
            _ => None,
        }
    }
}
