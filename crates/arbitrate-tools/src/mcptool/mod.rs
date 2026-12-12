//! MCP discovery, tool registration, and session prompt composition.

mod bridge;
mod prompt;

pub use bridge::{
    Bridge, Diagnostic, Discovery, DiscoveryError, DiscoveryOptions, Session, load_servers,
};
pub use prompt::{ServerInfo, ToolInfo, prompt_section};
