//! Placeholder subagent spawner trait (implemented by `arbitrate-agent` in M4).

use std::fmt;
use std::future::Future;
use std::pin::Pin;

/// Request passed across the tools-to-agent boundary without referencing agent types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnRequest {
    pub agent_type: String,
    pub prompt: String,
    pub model: Option<String>,
    pub max_turns: Option<u32>,
}

/// Result returned when a subagent completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnResult {
    pub subagent_id: String,
    pub output: String,
}

/// Failure raised while spawning or executing a subagent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnError {
    message: String,
}

impl SpawnError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SpawnError {}

pub type SpawnFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SpawnResult, SpawnError>> + Send + 'a>>;

/// Injected subagent spawner boundary. M2 defines the trait only; M4 wires it.
pub trait AgentSpawner: Send + Sync {
    fn spawn<'a>(&'a self, request: SpawnRequest) -> SpawnFuture<'a>;
}
