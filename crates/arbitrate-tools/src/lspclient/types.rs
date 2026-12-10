//! Minimal LSP 3.17 JSON-RPC types, language specs, call options, and error enum.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::cancel::CancelSignal;

/// Per-call timeout and cooperative cancellation options.
#[derive(Debug, Clone, Default)]
pub struct CallOptions {
    pub timeout: Option<Duration>,
    pub cancel: Option<CancelSignal>,
}

/// Subprocess launch configuration for a language server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerConfig {
    pub command: String,
    pub args: Vec<String>,
    /// Extra `"KEY=VALUE"` pairs layered on top of `childenv::sanitized(&[])`.
    pub env: Vec<String>,
}

/// 0-based LSP source position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

/// LSP source range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

/// LSP symbol location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub uri: String,
    pub range: Range,
}

/// Returned when the required language server executable is not found on `PATH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingBinaryError {
    pub command: String,
    pub install: String,
}

impl fmt::Display for MissingBinaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} not found in PATH; install: {}",
            self.command, self.install
        )
    }
}

impl std::error::Error for MissingBinaryError {}

/// Unified error type for LSP framing, transport, protocol, and manager operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspError {
    MissingBinary(MissingBinaryError),
    UnsupportedLanguage(String),
    Framing(String),
    Io(String),
    Rpc {
        code: i64,
        message: String,
    },
    Timeout,
    Cancelled,
    Closed,
    /// Connection was already dead before any frame was sent for this query
    /// (safe for `Manager::references` to re-select a fresh client).
    ClosedBeforeSend,
    QueueFull,
    CloseFailed(String),
    Protocol(String),
}

impl fmt::Display for LspError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingBinary(err) => fmt::Display::fmt(err, f),
            Self::UnsupportedLanguage(ext) => {
                write!(f, "no LSP server configured for {ext} files")
            }
            Self::Framing(msg) => write!(f, "lspclient framing error: {msg}"),
            Self::Io(msg) => write!(f, "lspclient io error: {msg}"),
            Self::Rpc { code, message } => write!(f, "lspclient rpc error {code}: {message}"),
            Self::Timeout => f.write_str("lspclient: request timed out"),
            Self::Cancelled => f.write_str("lspclient: request cancelled"),
            Self::Closed => f.write_str("lspclient: server connection closed"),
            Self::ClosedBeforeSend => {
                f.write_str("lspclient: server connection closed before sending request")
            }
            Self::QueueFull => f.write_str("lspclient: outbound write queue budget exceeded"),
            Self::CloseFailed(msg) => write!(f, "lspclient: close failed: {msg}"),
            Self::Protocol(msg) => write!(f, "lspclient protocol error: {msg}"),
        }
    }
}

impl std::error::Error for LspError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::MissingBinary(err) => Some(err),
            _ => None,
        }
    }
}

/// Static specification of one supported language server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
    pub install: &'static str,
    pub exts: &'static [&'static str],
    pub root_markers: &'static [&'static str],
}
