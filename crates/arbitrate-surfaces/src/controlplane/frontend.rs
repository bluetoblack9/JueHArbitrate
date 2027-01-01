//! Frontend / StreamSender ports and shared control-plane value types.

use arbitrate_tools::cancel::CancelSignal;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{fmt, future::Future, pin::Pin, sync::Arc};
use tokio::sync::mpsc;

/// Boxed `Send` future used across control-plane port traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Lightweight error type surfaced by `Frontend` and `StreamSender` implementations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendError(pub String);

impl fmt::Display for FrontendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FrontendError {}

impl From<String> for FrontendError {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for FrontendError {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Frontend-agnostic conversation key formatted as `"<frontend>:<native>"`.
///
/// The frontend prefix must be non-empty and must not contain `':'`; the native ID must be
/// non-empty and may itself contain `':'` (parsed by splitting on the first `':'`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConvID(String);

impl ConvID {
    /// Builds a validated `"<frontend>:<native>"` identifier.
    pub fn new(frontend: &str, native: &str) -> Option<Self> {
        if frontend.is_empty() || native.is_empty() || frontend.contains(':') {
            return None;
        }
        Some(Self(format!("{frontend}:{native}")))
    }

    /// Parses `"<frontend>:<native>"` by splitting on the first `':'`.
    pub fn parse(raw: &str) -> Option<Self> {
        let (frontend, native) = raw.split_once(':')?;
        if frontend.is_empty() || native.is_empty() {
            return None;
        }
        Some(Self(raw.to_owned()))
    }

    pub fn frontend_name(&self) -> &str {
        self.0
            .split_once(':')
            .map(|(frontend, _)| frontend)
            .expect("validated ConvID")
    }

    pub fn native(&self) -> &str {
        self.0
            .split_once(':')
            .map(|(_, native)| native)
            .expect("validated ConvID")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ConvID {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for ConvID {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ConvID {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw)
            .ok_or_else(|| de::Error::custom(format!("invalid conversation id: {raw:?}")))
    }
}

/// Normalized inbound message pushed by a `Frontend::run` loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inbound {
    pub conv: ConvID,
    pub text: String,
    pub sender: String,
    pub event_id: String,
    pub direct_at: bool,
}

/// Plain-text reply delivered back through `Frontend::send`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Live NDJSON event projected by `arbitrate -p --json` (17 flat fields).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEvent {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub index: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub delta: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub reasoning: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub args: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub result: String,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub prompt_tokens: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub completion_tokens: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub cache_hit_tokens: i64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub turns: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
}

/// Optional streaming extension implemented by frontends that support incremental updates.
pub trait StreamSender: Send + Sync {
    fn send_stream<'a>(
        &'a self,
        cancel: CancelSignal,
        conv: &'a ConvID,
        event: RunEvent,
    ) -> BoxFuture<'a, Result<(), FrontendError>>;
}

/// Frontend transport port for the remote control plane.
pub trait Frontend: Send + Sync {
    fn name(&self) -> &str;

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<Inbound>,
    ) -> BoxFuture<'a, Result<(), FrontendError>>;

    fn send<'a>(
        &'a self,
        cancel: CancelSignal,
        conv: &'a ConvID,
        reply: Reply,
    ) -> BoxFuture<'a, Result<(), FrontendError>>;

    fn stream_sender(&self) -> Option<Arc<dyn StreamSender>> {
        None
    }

    /// A request-local view pairing live events with the eventual reply, even
    /// if the executor admits another prompt before this reply is sent.
    fn for_run(&self) -> Option<Arc<dyn Frontend>> {
        None
    }
}
