//! Provider interfaces, adapters, and shared HTTP transport.

pub mod opencatalog;
pub mod provider;
pub mod transport;

pub use provider::{
    ChatRequest, Event, Message, Provider, ProviderError, ProviderFuture, ToolCall, ToolDef,
    TurnDone,
};

mod anthropic;
mod compatible;
mod gemini;
mod openai;
mod sse;

pub use anthropic::{AnthropicProvider, DEFAULT_ANTHROPIC_BASE_URL};
pub use compatible::CompatibleProvider;
pub use gemini::{DEFAULT_GEMINI_BASE_URL, GeminiProvider};
pub use openai::OpenAiProvider;
