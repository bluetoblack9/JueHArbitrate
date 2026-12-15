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
    let mut batch = ToolBatch::new(&[]);
    let mut state = State::default();
    let mut decision = RecoveryDecision::Unrecorded;
    for message in messages {
        if message.role != "tool" {
            batch = ToolBatch::new(if message.role == "assistant" {
                &message.tool_calls
            } else {
                &[]
            });
            continue;
        }

        let Some(call) = batch.consume(message) else {
            continue;
        };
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

struct ToolBatch<'a>(HashMap<&'a str, Option<&'a ToolCall>>);

impl<'a> ToolBatch<'a> {
    fn new(calls: &'a [ToolCall]) -> Self {
        let mut entries = HashMap::with_capacity(calls.len());
        for call in calls.iter().filter(|call| !call.id.is_empty()) {
            entries
                .entry(call.id.as_str())
                .and_modify(|entry| *entry = None)
                .or_insert(Some(call));
        }
        Self(entries)
    }

    fn consume(&mut self, result: &Message) -> Option<&'a ToolCall> {
        let entry = self.0.get_mut(result.tool_call_id.as_str())?;
        let call = (*entry)?;
        if call.name != result.name {
            return None;
        }
        entry.take()
    }
}

/// Keeps the matched calls and results of a final assistant tool batch containing a
/// plan result. Pairing uses the original calls, so filtering cannot resolve duplicate IDs.
pub fn repair_final_plan_batch(messages: &mut Vec<Message>) -> bool {
    let Some(index) = messages
        .iter()
        .rposition(|m| m.role == "assistant" && !m.tool_calls.is_empty())
    else {
        return false;
    };
    let mut batch = ToolBatch::new(&messages[index].tool_calls);
    let mut has_plan_result = false;
    let mut paired_ids = std::collections::HashSet::new();
    let paired_results = messages[index + 1..]
        .iter()
        .take_while(|m| m.role == "tool")
        .map(|result| {
            if let Some(call) = batch.consume(result) {
                has_plan_result |= matches!(call.name.as_str(), "plan" | "propose");
                paired_ids.insert(call.id.clone());
                true
            } else {
                false
            }
        })
        .collect::<Vec<_>>();
    if !has_plan_result {
        return false;
    }

    messages[index]
        .tool_calls
        .retain(|call| paired_ids.contains(&call.id));
    let end = index + 1 + paired_results.len();
    let mut paired_results = paired_results.into_iter();
    let mut position = 0;
    messages.retain(|_| {
        let keep = position <= index || position >= end || paired_results.next().unwrap();
        position += 1;
        keep
    });
    true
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
