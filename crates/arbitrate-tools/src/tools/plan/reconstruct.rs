use std::collections::HashMap;

use arbitrate_core::types::{Message, ToolCall};
use serde::Deserialize;

use super::{Action, REPLAY_PREFIX, State, Step, StepCall};
use crate::tools::propose::validate_steps;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryDecision {
    #[default]
    Unrecorded,
    Execute,
    Analyze,
    Exit,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecoveredPlan {
    pub decision: RecoveryDecision,
    pub steps: Vec<Step>,
    /// Zero-based active step.
    pub active: Option<usize>,
}

pub fn reconstruct_from_transcript(messages: &[Message]) -> (Vec<Step>, Option<usize>) {
    let recovered = reconstruct_workflow(messages);
    (recovered.steps, recovered.active)
}

/// Replays decisions and successful step results from the committed prefix.
pub fn reconstruct_workflow(messages: &[Message]) -> RecoveredPlan {
    let mut batch = HashMap::<&str, Option<&ToolCall>>::new();
    let mut state = State::default();
    let mut decision = RecoveryDecision::Unrecorded;
    for message in messages {
        if message.role != "tool" {
            batch.clear();
            if message.role == "assistant" {
                for call in &message.tool_calls {
                    if !call.id.is_empty() {
                        batch
                            .entry(call.id.as_str())
                            .and_modify(|entry| *entry = None)
                            .or_insert(Some(call));
                    }
                }
            }
            continue;
        }

        let Some(entry) = batch.get_mut(message.tool_call_id.as_str()) else {
            continue;
        };
        let Some(call) = *entry else {
            continue;
        };
        if call.name != message.name {
            continue;
        }
        *entry = None;

        let mut lines = message.content.lines();
        let marker = lines.next().unwrap_or_default();
        let replay = lines.next();
        match (call.name.as_str(), marker) {
            ("propose", "[plan: approved]" | "[plan: approved] (auto-approve-per-step)") => {
                if let Some(steps) = approved_steps(replay, &call.arguments) {
                    state = State::seeded(&steps);
                    decision = RecoveryDecision::Execute;
                } else {
                    state = State::default();
                    decision = RecoveryDecision::Analyze;
                }
            }
            ("propose", "[plan: cancelled]") => {
                state = State::default();
                decision = RecoveryDecision::Exit;
            }
            ("propose", "[plan: adjust requested]") => {
                decision = RecoveryDecision::Analyze;
            }
            ("plan", _) if decision == RecoveryDecision::Execute => {
                let Some(raw) = replay_args(replay, &call.arguments) else {
                    continue;
                };
                let Ok(step) = serde_json::from_str::<StepCall>(raw) else {
                    continue;
                };
                if matches_step_result(step, marker) {
                    let _ = state.apply(step);
                }
            }
            _ => {}
        }
    }
    RecoveredPlan {
        decision,
        steps: state.steps,
        active: state.active,
    }
}

fn replay_args<'a>(line: Option<&'a str>, legacy: &'a str) -> Option<&'a str> {
    match line {
        Some(line) if line.starts_with("[plan: replay") => line.strip_prefix(REPLAY_PREFIX),
        _ => Some(legacy),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayApproval {
    steps: Vec<String>,
}

#[derive(Deserialize)]
struct LegacyApproval {
    steps: Vec<String>,
}

fn approved_steps(line: Option<&str>, legacy: &str) -> Option<Vec<String>> {
    let steps = if let Some(line) = line.filter(|line| line.starts_with("[plan: replay")) {
        let raw = line.strip_prefix(REPLAY_PREFIX)?;
        serde_json::from_str::<ReplayApproval>(raw).ok()?.steps
    } else {
        serde_json::from_str::<LegacyApproval>(legacy).ok()?.steps
    };
    validate_steps(&steps).ok()?;
    Some(steps)
}

fn matches_step_result(call: StepCall, marker: &str) -> bool {
    let index = call.index;
    match call.action {
        Action::Start => {
            let prefix = format!("[plan: step {index} started]");
            marker
                .strip_prefix(&prefix)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(' '))
        }
        Action::Skip => marker == format!("[plan: step {index} skipped]"),
        Action::Complete => {
            let prefix = format!("[plan: step {index} complete, ");
            marker
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(" done]"))
                .and_then(|counts| counts.split_once('/'))
                .and_then(|(done, total)| {
                    Some((done.parse::<usize>().ok()?, total.parse::<usize>().ok()?))
                })
                .is_some_and(|(done, total)| done > 0 && done <= total)
        }
    }
}
