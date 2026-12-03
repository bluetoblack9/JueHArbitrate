//! Cross-layer callback traits and provider-neutral tool schema DTO.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use arbitrate_state::checkpoint::ActionSummary;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Provider-neutral frozen tool definition owned by `arbitrate-tools`.
/// `arbitrate-agent` projects this DTO into DeepSeek or generic `arbitrate-llm` wire types.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

/// Interactive permission approval payload surfaced to UI or test callbacks.
/// Mirrors `permission::Action` structured context (`kind`, optional `path`/`command`, `diff`, `summary`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub kind: String,
    pub path: Option<PathBuf>,
    pub command: Option<String>,
    pub diff: Option<String>,
    pub summary: String,
}

/// Decision returned by an [`ApprovalCallback`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    AllowOnce,
    AllowKindForSession,
    Deny { reason: Option<String> },
}

pub type ApprovalFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ApprovalDecision, String>> + Send + 'a>>;

pub trait ApprovalCallback: Send + Sync {
    fn approve<'a>(&'a self, request: &'a ApprovalRequest) -> ApprovalFuture<'a>;
}

/// Single selectable option in an [`AskQuestion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub preview: Option<String>,
}

/// Structured user question passed to [`AskUserCallback`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskQuestion {
    pub id: String,
    pub header: Option<String>,
    pub prompt: String,
    pub multi_select: bool,
    pub options: Vec<QuestionOption>,
}

/// Structured response for a single [`AskQuestion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskAnswer {
    pub chosen_ids: Vec<String>,
    pub free_text: String,
    pub cancelled: bool,
}

pub type AskUserFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<AskAnswer>, String>> + Send + 'a>>;

pub trait AskUserCallback: Send + Sync {
    fn ask<'a>(&'a self, questions: &'a [AskQuestion]) -> AskUserFuture<'a>;
}

/// File-CAS and turn-level git checkpoint hooks injected into mutating tools.
pub trait Snapshotter: Send + Sync {
    fn snapshot_file(&self, path: &Path) -> Result<(), String>;
    fn finalise_snapshot(&self, path: &Path, after_bytes: &[u8]) -> Result<(), String>;
    fn record_git_checkpoint(&self, summary: &ActionSummary) -> Result<(), String>;
}

/// Flat-rate API cost reporting hook (wired to `arbitrate_core::cache::Tracker`).
pub trait CostSink: Send + Sync {
    fn record_flat_cost(&self, usd: f64);
}
