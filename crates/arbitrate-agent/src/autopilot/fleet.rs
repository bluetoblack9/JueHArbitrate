//! Runs unattended jobs through the ordinary foreground subagent engine.

use super::{Fleet, Outcome, Status, Task};
use crate::subagent::Manager;
use arbitrate_core::{pricing, types::Usage};
use arbitrate_state::subagents::Tokens;
use arbitrate_tools::{cancel::CancelSignal, spawner::SpawnStatus};
use std::sync::Arc;

pub struct ManagerFleet {
    manager: Arc<Manager>,
    model: String,
}

impl ManagerFleet {
    pub fn new(manager: Arc<Manager>, model: String) -> Self {
        Self { manager, model }
    }
}

impl Fleet for ManagerFleet {
    async fn run(&self, task: Task, cancel: &CancelSignal) -> Outcome {
        let result = match self
            .manager
            .run_autopilot(&task.title, &task.prompt, cancel.clone())
            .await
        {
            Ok(result) => result,
            Err(error) => return Outcome::failed(task, error.to_string()),
        };
        let mut outcome = Outcome {
            task,
            summary: result.summary,
            ..Default::default()
        };
        if result.spawn.status == SpawnStatus::Completed {
            outcome.status = Status::Done;
            outcome.tokens = i64::try_from(
                result
                    .tokens
                    .prompt
                    .saturating_add(result.tokens.completion),
            )
            .unwrap_or(i64::MAX);
            outcome.cost_usd = token_cost(&self.model, result.tokens, self.manager.now());
        }
        if let Some(tree) = result.tree {
            let path = tree.path().to_owned();
            outcome.worktree = Some(path.clone());
            if result.stopped {
                if outcome.status == Status::Done && !cancel.is_cancelled() {
                    match tree.commit(&outcome.task.title, cancel).await {
                        Ok(evidence) => {
                            outcome.commit = evidence.sha;
                            outcome.files = evidence.files;
                            outcome.insertions = evidence.insertions;
                            outcome.deletions = evidence.deletions;
                            if let Some(diagnostic) = evidence.diagnostic {
                                self.manager.diagnostic(format!(
                                    "autopilot: {}: {diagnostic}",
                                    path.display()
                                ));
                            }
                        }
                        Err(diagnostic) => self
                            .manager
                            .diagnostic(format!("autopilot: {}: {diagnostic}", path.display())),
                    }
                }
                if let Err(error) = tree.release() {
                    self.manager
                        .diagnostic(format!("autopilot: {}: {error}", path.display()));
                }
            }
        }
        outcome
    }
}

fn token_cost(model: &str, tokens: Tokens, now: i64) -> f64 {
    if model.is_empty() {
        return 0.0;
    }
    let count = |value| i64::try_from(value).unwrap_or(i64::MAX);
    pricing::cost(
        model,
        pricing::current_tier(now),
        &Usage {
            prompt_cache_hit_tokens: count(tokens.cache_hit),
            prompt_cache_miss_tokens: count(tokens.prompt.saturating_sub(tokens.cache_hit)),
            completion_tokens: count(tokens.completion),
            ..Default::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_estimate_handles_raw_hits_above_prompt_and_missing_model() {
        let tokens = Tokens {
            prompt: 10,
            completion: 4,
            cache_hit: 14,
        };
        // The miss count saturates at zero, the raw hit count remains billable.
        assert!((token_cost("glm-5.3", tokens, 0) - 0.000_020).abs() < 1e-12);
        assert_eq!(token_cost("", tokens, 0), 0.0);
    }
}
