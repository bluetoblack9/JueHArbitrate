//! Scrollback notices for completed memory observations.

use arbitrate_agent::memory_hook::{ObserveOutcome, ObserveResult};

use crate::render::Block;

pub fn notice(result: ObserveResult) -> Block {
    match result.outcome {
        ObserveOutcome::Saved => {
            Block::Notice(format!("  · saved to M: {} (auto-sourced)", result.tagline,))
        }
        ObserveOutcome::Confirmed => Block::Error(format!(
            "  ! observe: entry {:?} is already confirmed and was left intact. Use memory_remember to update it.",
            result.name,
        )),
        ObserveOutcome::WriteError(error) => Block::Error(format!(
            "  ! observe: writing {:?} failed: {error}",
            result.name,
        )),
    }
}
