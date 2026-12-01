//! Provider interfaces, adapters, and shared HTTP transport.

pub mod provider;
pub mod transport;

pub use provider::{
    ChatRequest, Event, Message, Provider, ProviderError, ProviderFuture, ToolCall, ToolDef,
    TurnDone,
};

mod openai;
pub use openai::OpenAiProvider;
