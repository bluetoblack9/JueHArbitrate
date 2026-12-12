//! Bounded JSON-RPC 2.0 transport for MCP stdio connections.

mod client;
mod process;
mod types;

pub use client::{Client, Error, ErrorKind, Limits};
pub use types::{
    CallToolResult, ContentBlock, InitializeResult, PROTOCOL_VERSION, ServerInfo, ToolDef,
};
