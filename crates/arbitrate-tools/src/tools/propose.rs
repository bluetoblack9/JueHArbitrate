use std::fmt::Write;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;

use crate::askuser::{AskAnswer, AskQuestion, Mode, Policy, QuestionOption};
use crate::cancel::ExecContext;
use crate::permission::Workflow;
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, missing_field, truncate_args,
    unmarshal_strict,
};

use super::ask_user::{await_picker, check_cancel, validate_selection};
use super::plan::{REPLAY_PREFIX, artifact};

const NAME: &str = "propose";
const FIELDS: &[&str] = &["problem", "steps", "why_now"];
const SCHEMA: &str = r#"{
    "type":"object","additionalProperties":false,"required":["problem","steps"],
    "properties":{
        "problem":{"type":"string","description":"Self-contained problem statement."},
        "steps":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"string","maxLength":200}},
        "why_now":{"type":"string","description":"Optional rationale or assumptions."}
    }
}"#;

pub trait Sink: Send + Sync {
    fn approved(&self, steps: &[String], batch: bool);
    fn adjust_requested(&self, feedback: &str);
    fn cancelled(&self);
}

pub trait DuplicateChecker: Send + Sync {
    /// Returns the currently approved step text in order, if approval is active.
    fn active_approved_steps(&self) -> Option<Vec<String>>;
}

pub trait ProgressReporter: Send + Sync {
    fn progress_summary(&self) -> String;
}

pub trait ContextReceiver: Send + Sync {
    fn on_propose_start(&self, problem: &str, steps: &[String], why_now: &str);
}

pub trait ArtifactReporter: Send + Sync {
    /// Reports an already attempted host-side write, if one was configured.
    fn last_artifact_status(&self) -> Result<Option<PathBuf>, String>;
}

#[derive(Default)]
pub struct Options {
    pub duplicate_checker: Option<Arc<dyn DuplicateChecker>>,
    pub progress_reporter: Option<Arc<dyn ProgressReporter>>,
    pub context_receiver: Option<Arc<dyn ContextReceiver>>,
    pub artifact_reporter: Option<Arc<dyn ArtifactReporter>>,
    pub artifact_writer: Option<artifact::Writer>,
}

pub struct Propose {
    policy: Arc<Policy>,
    sink: Arc<dyn Sink>,
    options: Options,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Args {
    problem: String,
    steps: Vec<String>,
    why_now: String,
}

pub(super) fn validate_steps(steps: &[String]) -> Result<(), &'static str> {
    if !(1..=20).contains(&steps.len()) {
        return Err("expected 1–20 steps");
    }
    for step in steps {
        if step.trim().is_empty() || step.chars().count() > 200 {
            return Err("each step must contain 1–200 characters and cannot be whitespace only");
        }
    }
    Ok(())
}

impl Propose {
    pub fn new(policy: Arc<Policy>, sink: Arc<dyn Sink>, options: Options) -> Self {
        Self {
            policy,
            sink,
            options,
        }
    }

    fn is_duplicate(&self, args: &Args) -> bool {
        self.options
            .duplicate_checker
            .as_ref()
            .and_then(|checker| checker.active_approved_steps())
            .is_some_and(|approved| {
                approved
                    .iter()
                    .map(|step| step.trim())
                    .eq(args.steps.iter().map(|step| step.trim()))
            })
    }

    fn approved(&self, ctx: &ExecContext, args: &Args, batch: bool) -> String {
        self.sink.approved(&args.steps, batch);
        let artifact = if ctx.is_cancelled() {
            Ok(None)
        } else if let Some(writer) = &self.options.artifact_writer {
            writer
                .write(&args.problem, &args.steps, &args.why_now, ctx.cancel())
                .map_err(|error| error.to_string())
        } else {
            self.options
                .artifact_reporter
                .as_ref()
                .map_or(Ok(None), |reporter| reporter.last_artifact_status())
        };

        let (marker, info) = if batch {
            (
                "[plan: approved] (auto-approve-per-step)",
                "The user approved the proposal with per-step pre-approval. Start each step with plan before its writes, edits or Bash commands. Complete the step to revoke pre-approval.",
            )
        } else {
            (
                "[plan: approved]",
                "The user approved the proposal. Execute the steps in order and track progress with plan. Writes, edits and Bash commands use per-call confirmation.",
            )
        };
        let replay = serde_json::json!({ "steps": args.steps });
        let mut result = format!("{marker}\n{REPLAY_PREFIX}{replay}\n{info}\n\nApproved plan:");
        append_steps(&mut result, &args.steps);
        match artifact {
            Ok(Some(path)) => {
                let _ = write!(result, "\n\nPlan artifact: {}", path.display());
            }
            Err(error) => {
                let _ = write!(
                    result,
                    "\n\n(note: plan artifact write failed: {}. Workflow continues.)",
                    truncate_args(&error, 512)
                );
            }
            Ok(None) => {}
        }
        result
    }

    fn apply_answer(&self, ctx: &ExecContext, args: &Args, answer: &AskAnswer) -> String {
        let choice = answer.chosen_ids.first().map(String::as_str);
        if answer.cancelled || choice == Some("cancel") {
            self.sink.cancelled();
            return "[plan: cancelled]\nThe user cancelled the proposal and exited plan mode. Wait for the next instruction.".into();
        }
        if matches!(choice, Some("approve" | "approve_batch")) {
            return self.approved(ctx, args, choice == Some("approve_batch"));
        }
        self.sink.adjust_requested(&answer.free_text);
        let mut result = String::from(
            "[plan: adjust requested]\nRevise the plan with the user before proposing again.",
        );
        if !answer.free_text.is_empty() {
            let _ = write!(result, "\n\nUser feedback: {}", answer.free_text);
        }
        if !ctx.is_cancelled()
            && let Some(reporter) = &self.options.progress_reporter
        {
            let progress = reporter.progress_summary();
            if !progress.is_empty() {
                let _ = write!(result, "\n\nPrevious plan progress: {progress}");
            }
        }
        result
    }
}

impl Tool for Propose {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        "Present a concrete plan and wait for the user to approve, adjust or cancel it. Present the problem and ordered, verifiable steps. Use ask_user for clarifying questions."
    }

    fn schema_json(&self) -> &str {
        SCHEMA
    }

    fn plan_analyze_check(&self, _: &str) -> PlanAnalyzeDecision {
        PlanAnalyzeDecision::Allow
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: Args = unmarshal_strict(NAME, raw, FIELDS)?;
            if args.problem.trim().is_empty() {
                return Err(missing_field(NAME, "problem", raw, FIELDS));
            }
            if args.steps.is_empty() {
                return Err(missing_field(NAME, "steps", raw, FIELDS));
            }
            validate_steps(&args.steps)
                .map_err(|error| ToolError::InvalidArgs(format!("{NAME}: {error}")))?;
            check_cancel(ctx, NAME)?;
            if self.policy.mode() == Mode::Disabled {
                return Err(ToolError::Execution(
                    "propose: interactive approval is disabled in this mode".into(),
                ));
            }
            if ctx.workflow() == Workflow::PlanExecute && self.is_duplicate(&args) {
                check_cancel(ctx, NAME)?;
                if ctx.workflow() == Workflow::PlanExecute {
                    let mut result = String::from(
                        "[plan: duplicate]\nThe user already approved these steps. Continue the active plan or ask a clarifying question.",
                    );
                    append_steps(&mut result, &args.steps);
                    return Ok(result);
                }
            }

            check_cancel(ctx, NAME)?;
            if let Some(receiver) = &self.options.context_receiver {
                receiver.on_propose_start(&args.problem, &args.steps, &args.why_now);
            }
            let question = build_question(&args);
            let answer = await_picker(ctx, NAME, self.policy.ask_decision(&question)).await?;
            validate_selection(&question, &answer)
                .map_err(|error| ToolError::Execution(format!("{NAME}: {error}")))?;
            check_cancel(ctx, NAME)?;
            Ok(self.apply_answer(ctx, &args, &answer))
        })
    }
}

fn build_question(args: &Args) -> AskQuestion {
    let mut prompt = args.problem.clone();
    if !args.why_now.is_empty() {
        let _ = write!(prompt, "\n\nWhy now: {}", args.why_now);
    }
    prompt.push_str("\n\nPlan:");
    append_steps(&mut prompt, &args.steps);
    AskQuestion {
        id: String::new(),
        header: None,
        prompt,
        multi_select: false,
        options: [
            ("approve", "Go ahead — ask per call"),
            ("approve_batch", "Go ahead — auto-approve per step"),
            ("adjust", "Adjust"),
            ("cancel", "Cancel /plan"),
        ]
        .into_iter()
        .map(|(id, label)| QuestionOption {
            id: id.into(),
            label: label.into(),
            description: None,
            preview: None,
        })
        .collect(),
    }
}

fn append_steps(text: &mut String, steps: &[String]) {
    for (index, step) in steps.iter().enumerate() {
        let _ = write!(text, "\n  {}. {step}", index + 1);
    }
}
