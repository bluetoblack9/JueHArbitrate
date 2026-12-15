pub mod artifact;
mod reconstruct;

pub use reconstruct::{
    RecoveredPlan, RecoveryDecision, reconstruct_from_transcript, reconstruct_workflow,
    repair_final_plan_batch,
};

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::cancel::ExecContext;
use crate::permission::{PermissionError, Workflow};
use crate::registry::{Tool, ToolError, ToolFuture, missing_field, unmarshal_strict};

use super::ask_user::check_cancel;

pub(super) const REPLAY_PREFIX: &str = "[plan: replay v1] ";
const NAME: &str = "plan";
const FIELDS: &[&str] = &["action", "index"];
const SCHEMA: &str = r#"{
    "type":"object","additionalProperties":false,"required":["action","index"],
    "properties":{"action":{"type":"string","enum":["start","complete","skip"]},
        "index":{"type":"integer","minimum":1,"description":"1-based step index."}}
}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    InProgress,
    Completed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub text: String,
    pub status: Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start,
    Complete,
    Skip,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StepCall {
    action: Action,
    index: usize,
}

/// Observes application of an action (with a 1-based index) or replacement
/// of the plan. The active cursor in the snapshot is zero-based.
pub trait Sink: Send + Sync {
    fn step_changed(
        &self,
        action: Option<(Action, usize)>,
        steps: Vec<Step>,
        active: Option<usize>,
    );
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct State {
    steps: Vec<Step>,
    active: Option<usize>,
}

impl State {
    fn seeded(steps: &[String]) -> Self {
        Self {
            steps: steps
                .iter()
                .map(|text| Step {
                    text: text.clone(),
                    status: Status::Pending,
                })
                .collect(),
            active: None,
        }
    }

    fn split(self) -> (Vec<Step>, Option<usize>) {
        (self.steps, self.active)
    }

    fn apply(&mut self, call: StepCall) -> Result<Option<usize>, ToolError> {
        if self.steps.is_empty() {
            return Err(ToolError::Execution(
                "plan: no active plan. Get user approval with propose first".into(),
            ));
        }
        let index = call
            .index
            .checked_sub(1)
            .filter(|index| *index < self.steps.len())
            .ok_or_else(|| {
                ToolError::InvalidArgs(format!(
                    "plan: index {} out of range (use 1–{})",
                    call.index,
                    self.steps.len()
                ))
            })?;
        let mut demoted = None;
        match call.action {
            Action::Start => {
                if let Some(previous) = self.active.replace(index)
                    && previous != index
                    && self.steps[previous].status == Status::InProgress
                {
                    self.steps[previous].status = Status::Pending;
                    demoted = Some(previous + 1);
                }
                self.steps[index].status = Status::InProgress;
            }
            Action::Complete | Action::Skip => {
                self.steps[index].status = match call.action {
                    Action::Complete => Status::Completed,
                    _ => Status::Skipped,
                };
                if self.active == Some(index) {
                    self.active = None;
                }
            }
        }
        Ok(demoted)
    }
}

pub struct Plan {
    state: Mutex<State>,
    sink: Option<Arc<dyn Sink>>,
}

impl Plan {
    pub fn new(sink: Option<Arc<dyn Sink>>) -> Self {
        Self {
            state: Mutex::new(State::default()),
            sink,
        }
    }

    pub fn seed(&self, steps: &[String]) {
        let (steps, active) = State::seeded(steps).split();
        self.restore(steps, active);
    }

    pub fn clear(&self) {
        self.seed(&[]);
    }

    pub fn snapshot(&self) -> (Vec<Step>, Option<usize>) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .split()
    }

    pub fn restore(&self, steps: Vec<Step>, active: Option<usize>) {
        let active = active.filter(|index| *index < steps.len());
        let replacement = State { steps, active };
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            *state = replacement.clone();
        }
        if let Some(sink) = &self.sink {
            sink.step_changed(None, replacement.steps, replacement.active);
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    action: Option<Action>,
    index: Option<usize>,
}

impl Tool for Plan {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        "Track execution of an approved plan. Start a step before working on it, then complete it. Skip only when the user has approved omitting the step."
    }

    fn schema_json(&self) -> &str {
        SCHEMA
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: Args = unmarshal_strict(NAME, raw, FIELDS)?;
            let call = StepCall {
                action: args
                    .action
                    .ok_or_else(|| missing_field(NAME, "action", raw, FIELDS))?,
                index: args
                    .index
                    .ok_or_else(|| missing_field(NAME, "index", raw, FIELDS))?,
            };
            let (snapshot, demoted) = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if ctx.workflow() == Workflow::PlanAnalyze {
                    return Err(PermissionError::denied("plan mode: plan is not allowed").into());
                }
                check_cancel(ctx, NAME)?;
                let demoted = state.apply(call)?;
                (state.clone(), demoted)
            };
            let result = step_result(call, &snapshot, demoted);
            if let Some(sink) = &self.sink {
                sink.step_changed(
                    Some((call.action, call.index)),
                    snapshot.steps,
                    snapshot.active,
                );
            }
            Ok(result)
        })
    }
}

fn step_result(call: StepCall, state: &State, demoted: Option<usize>) -> String {
    use std::fmt::Write;

    let index = call.index;
    let marker = match call.action {
        Action::Start => format!("[plan: step {index} started]"),
        Action::Complete => {
            let done = state
                .steps
                .iter()
                .filter(|step| step.status == Status::Completed)
                .count();
            format!(
                "[plan: step {index} complete, {done}/{} done]",
                state.steps.len()
            )
        }
        Action::Skip => format!("[plan: step {index} skipped]"),
    };
    let replay = serde_json::to_string(&call).expect("StepCall serializes to JSON");
    let mut result = format!("{marker}\n{REPLAY_PREFIX}{replay}");
    if call.action == Action::Start {
        let _ = write!(result, "\n{}", state.steps[index - 1].text);
    }
    if call.action == Action::Complete
        && state
            .steps
            .iter()
            .all(|step| step.status == Status::Completed)
    {
        result.push_str("\nAll steps complete. Summarize the outcome for the user.");
    }
    if let Some(previous) = demoted {
        let _ = write!(
            result,
            "\nStep {previous} was still in progress and has been reset to pending."
        );
    }
    result
}
