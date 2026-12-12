use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::askuser::{
    AskAnswer, AskQuestion, AskUserError, Batch, Policy, QuestionOption, validate_answer,
    validate_batch, validate_question,
};
use crate::cancel::ExecContext;
use crate::registry::{PlanAnalyzeDecision, Tool, ToolError, ToolFuture, unmarshal_strict};

const NAME: &str = "ask_user";
const FIELDS: &[&str] = &["question", "header", "options", "multi_select", "questions"];
macro_rules! question_properties {
    () => {
        r#""question":{"type":"string"},
            "header":{"type":"string"},
            "options":{"type":"array","minItems":2,"maxItems":4,"items":{
                "type":"object","required":["id","label"],"additionalProperties":false,
                "properties":{"id":{"type":"string","description":"Stable ID. The ID other is reserved."},
                    "label":{"type":"string"},"description":{"type":"string"},"preview":{"type":"string"}}
            }},
            "multi_select":{"type":"boolean"}"#
    };
}
const SCHEMA: &str = concat!(
    r#"{"type":"object","additionalProperties":false,"properties":{"#,
    question_properties!(),
    r#","questions":{"type":"array","minItems":1,"maxItems":4,"items":{
        "type":"object","required":["question","options"],"additionalProperties":false,"properties":{"#,
    question_properties!(),
    r#"}}}},"anyOf":[{"required":["question","options"]},{"required":["questions"]}]}"#,
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionArgs {
    id: String,
    label: String,
    description: Option<String>,
    preview: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct QuestionArgs {
    question: String,
    header: Option<String>,
    multi_select: bool,
    options: Vec<OptionArgs>,
}

impl From<QuestionArgs> for AskQuestion {
    fn from(args: QuestionArgs) -> Self {
        Self {
            id: String::new(),
            header: args.header,
            prompt: args.question,
            multi_select: args.multi_select,
            options: args
                .options
                .into_iter()
                .map(|option| QuestionOption {
                    id: option.id,
                    label: option.label,
                    description: option.description,
                    preview: option.preview,
                })
                .collect(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Args {
    question: String,
    header: Option<String>,
    multi_select: bool,
    options: Vec<OptionArgs>,
    questions: Vec<QuestionArgs>,
}

#[derive(Serialize)]
struct Answer {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    chosen_ids: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    free_text: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    cancelled: bool,
}

#[derive(Serialize)]
struct Answers {
    answers: Vec<Answer>,
}

pub struct AskUser {
    policy: Arc<Policy>,
}

impl AskUser {
    pub fn new(policy: Arc<Policy>) -> Self {
        Self { policy }
    }
}

impl Tool for AskUser {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        "Ask the user to choose between 2–4 options. Use questions for up to four independent decisions in one picker. Options may include a description and a plain-text preview."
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
            let v2 = !args.questions.is_empty();
            let batch = if v2 {
                let batch = Batch {
                    questions: args.questions.into_iter().map(Into::into).collect(),
                };
                validate_batch(&batch).map_err(invalid_args)?;
                batch
            } else {
                let question = QuestionArgs {
                    question: args.question,
                    header: args.header,
                    multi_select: args.multi_select,
                    options: args.options,
                }
                .into();
                validate_question(&question).map_err(invalid_args)?;
                Batch {
                    questions: vec![question],
                }
            };

            let answers = await_picker(ctx, NAME, self.policy.ask_batch(&batch)).await?;
            let answers = batch
                .questions
                .iter()
                .zip(answers)
                .map(|(question, answer)| {
                    validate_selection(question, &answer).map_err(|e| picker_error(NAME, e))?;
                    Ok(Answer {
                        chosen_ids: answer.chosen_ids,
                        free_text: answer.free_text,
                        cancelled: answer.cancelled,
                    })
                })
                .collect::<Result<Vec<_>, ToolError>>()?;
            let json = if v2 {
                serde_json::to_string(&Answers { answers })
            } else {
                serde_json::to_string(&answers[0])
            };
            json.map_err(|error| ToolError::Execution(format!("{NAME}: {error}")))
        })
    }
}

fn invalid_args(error: AskUserError) -> ToolError {
    ToolError::InvalidArgs(format!("{NAME}: {error}"))
}

fn picker_error(tool: &str, error: AskUserError) -> ToolError {
    ToolError::Execution(format!("{tool}: {error}"))
}

pub(super) fn check_cancel(ctx: &ExecContext, tool: &str) -> Result<(), ToolError> {
    if ctx.is_cancelled() {
        Err(ToolError::Cancelled(tool.into()))
    } else {
        Ok(())
    }
}

pub(super) async fn await_picker<T>(
    ctx: &ExecContext,
    tool: &str,
    picker: impl Future<Output = Result<T, AskUserError>>,
) -> Result<T, ToolError> {
    let answer = if let Some(cancel) = ctx.cancel() {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ToolError::Cancelled(tool.into())),
            answer = picker => answer,
        }
    } else {
        picker.await
    };
    check_cancel(ctx, tool)?;
    answer.map_err(|error| picker_error(tool, error))
}

pub(super) fn validate_selection(
    question: &AskQuestion,
    answer: &AskAnswer,
) -> Result<(), AskUserError> {
    validate_answer(answer)?;
    if !question.multi_select && answer.chosen_ids.len() > 1 {
        return Err(AskUserError::InvalidAnswer(
            "single-select questions accept one option".into(),
        ));
    }
    let mut seen = HashSet::new();
    for id in &answer.chosen_ids {
        if !question.options.iter().any(|option| &option.id == id) {
            return Err(AskUserError::InvalidAnswer("unknown option ID".into()));
        }
        if !seen.insert(id) {
            return Err(AskUserError::InvalidAnswer("duplicate option ID".into()));
        }
    }
    Ok(())
}
