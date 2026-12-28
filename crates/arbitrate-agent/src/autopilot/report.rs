use arbitrate_core::pricing::format_cost;
use std::fmt::Write as _;

use super::{Outcome, Status};

/// Aggregated results in decomposition order, including material for later review.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub goal: String,
    pub outcomes: Vec<Outcome>,
    pub done: usize,
    pub failed: usize,
    pub total_tokens: i64,
    pub total_cost_usd: f64,
}

impl Report {
    pub(super) fn from_outcomes(goal: &str, outcomes: Vec<Outcome>) -> Self {
        let mut report = Self {
            goal: goal.into(),
            outcomes,
            ..Self::default()
        };
        for outcome in &report.outcomes {
            match outcome.status {
                Status::Done => report.done += 1,
                Status::Failed => report.failed += 1,
            }
            report.total_tokens = report.total_tokens.saturating_add(outcome.tokens);
            report.total_cost_usd += outcome.cost_usd;
        }
        report
    }

    pub fn event(&self) -> &'static str {
        if self.done == 0 && self.failed > 0 {
            "autopilot.failed"
        } else {
            "autopilot.completed"
        }
    }

    pub fn title(&self) -> String {
        format!("autopilot: {}/{} done", self.done, self.outcomes.len())
    }

    pub fn body(&self) -> String {
        let mut goal = truncate(&self.goal, 60).to_owned();
        if goal.len() < self.goal.len() {
            goal.push('…');
        }
        let mut body = format!(
            "autopilot {goal:?} — {}/{} done",
            self.done,
            self.outcomes.len()
        );
        if self.failed > 0 {
            write!(body, ", {} failed", self.failed).expect("write to a String");
        }
        write!(body, ", {}", format_cost(self.total_cost_usd)).expect("write to a String");
        for outcome in &self.outcomes {
            let mark = match outcome.status {
                Status::Done => '✓',
                Status::Failed => '✗',
            };
            write!(body, "\n  {mark} {}", outcome.task.title).expect("write to a String");
            if !outcome.commit.is_empty() {
                write!(body, "  [{}]", outcome.commit).expect("write to a String");
            }
            if let Some(path) = &outcome.worktree {
                write!(body, "  → {}", path.display()).expect("write to a String");
            }
            write!(
                body,
                "  Δ{}f +{}/-{} · {}tok · {}",
                outcome.files,
                outcome.insertions,
                outcome.deletions,
                outcome.tokens,
                format_cost(outcome.cost_usd),
            )
            .expect("write to a String");
        }
        body
    }
}

pub(super) fn truncate(text: &str, bytes: usize) -> &str {
    let mut end = text.len().min(bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
