//! Checkpoint domain types decoupled from upper permission policies.

use serde::{Deserialize, Serialize};

/// State-layer classification of a destructive action that may trigger a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Write,
    Edit,
    MutatingBash,
}

/// Summary passed by upper layers when requesting a turn-level git checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionSummary {
    pub kind: ChangeKind,
    pub label: String,
}
