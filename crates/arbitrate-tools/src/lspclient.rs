//! Lightweight LSP 3.17 client and 3-language session manager (`gopls`,
//! `pyright-langserver`, `typescript-language-server`).

use std::time::Duration;

mod client;
mod framing;
mod manager;
mod types;

pub const DEFAULT_INIT_TIMEOUT: Duration = Duration::from_secs(30);
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
pub const DEFAULT_CANCEL_DRAIN_GRACE: Duration = Duration::from_secs(2);
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
pub const MAX_HEADER_LINES: usize = 64;
pub const MAX_OUTBOUND_QUEUE_MESSAGES: usize = 64;
pub const MAX_OUTBOUND_QUEUE_BYTES: usize = 16 * 1024 * 1024;

pub use client::{Client, CloseAttempt, CustomReaperFn};
pub use framing::{frame_bytes, read_message, write_message};
pub use manager::{
    LANGUAGES, LaunchHandle, LauncherFn, LauncherFuture, Manager, detect_language, path_to_uri,
    uri_to_path,
};
pub use types::{
    CallOptions, LanguageSpec, Location, LspError, MissingBinaryError, Position, Range,
    ServerConfig,
};
