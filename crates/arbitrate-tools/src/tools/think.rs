use std::fmt::Write;
use std::sync::Arc;

use arbitrate_core::types::{Message, Usage};
use arbitrate_deepseek::{
    Client, StreamEvent,
    wire::{ChatRequest, MODEL_V41_FLASH, ThinkingMode},
};
use serde::Deserialize;

use crate::cancel::ExecContext;
use crate::registry::{
    PlanAnalyzeDecision, StreamDelta, StreamPush, Tool, ToolError, ToolFuture, floor_char_boundary,
    missing_field, truncate_args, unmarshal_strict,
};

use super::deepseek_request::{RequestCancel, provider_error};
use super::file_query::check_cancelled;

const NAME: &str = "think";
const FIELDS: &[&str] = &["task", "reflect", "context"];
const SCHEMA: &str = r#"{
    "type":"object","additionalProperties":false,"required":["task"],
    "properties":{"task":{"type":"string","description":"Self-contained task or question."},
        "reflect":{"type":"boolean","description":"Review recent work."},
        "context":{"type":"string","description":"Optional material for the standalone request."}}
}"#;
const PLAN_SYSTEM: &str = "You are a careful step-by-step reasoner. Break down the task and identify the major decisions and risks. End with an Answer section containing the actionable conclusion.";
const REVIEW_SYSTEM: &str = "You are a code-review reasoner. Review the supplied work and report the most consequential issues, missing cases or risks in severity order. End with an Answer section containing concrete fixes or state that the work looks correct.";
const PREFIX_LIMIT: usize = 4000;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Args {
    task: String,
    reflect: bool,
    context: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Settings {
    pub model: String,
    pub effort: String,
}

pub type SettingsFn = dyn Fn() -> Settings + Send + Sync;

pub struct Think {
    client: Arc<Client>,
    current: Arc<SettingsFn>,
}

impl Think {
    pub fn new(client: Arc<Client>, current: Arc<SettingsFn>) -> Self {
        Self { client, current }
    }

    fn request(&self, raw: &str) -> Result<ChatRequest, ToolError> {
        let args: Args = unmarshal_strict(NAME, raw, FIELDS)?;
        if args.task.trim().is_empty() {
            return Err(missing_field(NAME, "task", raw, FIELDS));
        }
        let settings = (self.current)();
        let model = if settings.model.is_empty() {
            MODEL_V41_FLASH.into()
        } else {
            settings.model
        };
        let effort = match settings.effort.as_str() {
            "high" | "max" => "max",
            _ => "high",
        };
        let system = if args.reflect {
            REVIEW_SYSTEM
        } else {
            PLAN_SYSTEM
        };
        let mut user = args.task;
        if !args.context.is_empty() {
            user.push_str("\n\n--- context ---\n");
            user.push_str(&args.context);
        }
        Ok(ChatRequest {
            model,
            messages: vec![
                Message {
                    role: "system".into(),
                    content: system.into(),
                    ..Default::default()
                },
                Message {
                    role: "user".into(),
                    content: user,
                    ..Default::default()
                },
            ],
            thinking: Some(ThinkingMode {
                kind: "enabled".into(),
            }),
            reasoning_effort: effort.into(),
            ..Default::default()
        })
    }
}

impl Tool for Think {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        "Ask DeepSeek in thinking mode to plan or review a self-contained task. Returns reasoning and the final answer. Set reflect to review recent work."
    }

    fn schema_json(&self) -> &str {
        SCHEMA
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn plan_analyze_check(&self, _: &str) -> PlanAnalyzeDecision {
        PlanAnalyzeDecision::Allow
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            check_cancelled(ctx)?;
            let request = self.request(raw)?;
            check_cancelled(ctx)?;
            let cancel = RequestCancel::new(ctx);
            let response = self
                .client
                .chat(&request, &mut cancel.receiver())
                .await
                .map_err(|error| provider_error(ctx, NAME, error))?;
            check_cancelled(ctx)?;
            let choice = response.choices.first().ok_or_else(|| {
                ToolError::Execution(format!("{NAME}: reasoner returned no choices"))
            })?;
            let mut reasoning = Prefix::default();
            reasoning.push(&choice.message.reasoning_content);
            let mut answer = Prefix::default();
            answer.push(&choice.message.content);
            Ok(format_result(
                &request.model,
                response.usage,
                reasoning,
                answer,
            ))
        })
    }

    fn execute_stream<'a>(
        &'a self,
        ctx: &'a ExecContext,
        raw: &'a str,
        push: StreamPush<'a>,
    ) -> ToolFuture<'a> {
        Box::pin(async move {
            check_cancelled(ctx)?;
            let request = self.request(raw)?;
            check_cancelled(ctx)?;
            let cancel = RequestCancel::new(ctx);
            let mut events = self
                .client
                .chat_stream(&request, cancel.receiver())
                .await
                .map_err(|error| provider_error(ctx, NAME, error))?;

            let mut reasoning = Prefix::default();
            let mut answer = Prefix::default();
            loop {
                let event = if let Some(signal) = ctx.cancel() {
                    tokio::select! {
                        biased;
                        () = signal.cancelled() => return Err(ToolError::Cancelled(NAME.into())),
                        event = events.recv() => event,
                    }
                } else {
                    events.recv().await
                };
                check_cancelled(ctx)?;
                match event {
                    Some(StreamEvent::ReasoningDelta(delta)) => {
                        reasoning.push(&delta);
                        push(StreamDelta {
                            delta,
                            reasoning: true,
                        })?;
                    }
                    Some(StreamEvent::Delta(delta)) => {
                        answer.push(&delta);
                        push(StreamDelta {
                            delta,
                            reasoning: false,
                        })?;
                    }
                    Some(StreamEvent::Done {
                        usage,
                        finish_reason,
                    }) => {
                        if finish_reason.trim().is_empty() {
                            return Err(ToolError::Execution(format!(
                                "{NAME}: missing stream finish reason"
                            )));
                        }
                        if finish_reason.starts_with("stream_error:")
                            || finish_reason.starts_with("decode_error:")
                        {
                            return Err(ToolError::Execution(format!(
                                "{NAME}: {}",
                                truncate_args(&finish_reason, 512),
                            )));
                        }
                        return Ok(format_result(&request.model, usage, reasoning, answer));
                    }
                    Some(StreamEvent::ToolCallDelta(_)) => {}
                    None => {
                        return Err(ToolError::Execution(format!(
                            "{NAME}: stream closed before completion"
                        )));
                    }
                }
            }
        })
    }
}

#[derive(Default)]
struct Prefix {
    text: String,
    omitted: usize,
}

impl Prefix {
    fn push(&mut self, text: &str) {
        let end = if self.omitted == 0 {
            floor_char_boundary(text, PREFIX_LIMIT - self.text.len())
        } else {
            0
        };
        self.text.push_str(&text[..end]);
        self.omitted = self.omitted.saturating_add(text.len() - end);
    }

    fn finish(mut self) -> String {
        if self.omitted != 0 {
            let _ = write!(self.text, "\n…[truncated {} bytes]", self.omitted);
        }
        self.text
    }
}

fn format_result(model: &str, usage: Usage, reasoning: Prefix, answer: Prefix) -> String {
    format!(
        "=== Think ({model} · thinking) ===\nusage: prompt {}, completion {}, cache hit {} / miss {}\n\n--- reasoning ---\n{}\n\n--- answer ---\n{}",
        usage.prompt_tokens,
        usage.completion_tokens,
        usage.prompt_cache_hit_tokens,
        usage.prompt_cache_miss_tokens,
        reasoning.finish(),
        answer.finish(),
    )
}
