use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use arbitrate_deepseek::{Client, FimRequest};
use serde::Deserialize;

use crate::cancel::ExecContext;
use crate::permission::{PermissionError, Workflow};
use crate::registry::{Tool, ToolError, ToolFuture, missing_field, unmarshal_strict};

use super::deepseek_request::{RequestCancel, provider_error};
use super::file_query::{authorize_read, check_cancelled};

const NAME: &str = "fim_complete";
const FIELDS: &[&str] = &["path", "before_marker", "after_marker", "max_tokens"];
const SCHEMA: &str = r#"{
    "type":"object","additionalProperties":false,"required":["path","before_marker"],
    "properties":{"path":{"type":"string"},"before_marker":{"type":"string","minLength":1},
        "after_marker":{"type":"string"},
        "max_tokens":{"type":"integer","description":"Defaults to 256 for non-positive values. Clamped to 2048."}}
}"#;
const INPUT_BYTES: u64 = 1024 * 1024;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Args {
    path: String,
    before_marker: String,
    after_marker: String,
    max_tokens: i64,
}

pub struct FimComplete {
    client: Arc<Client>,
    startup_model: String,
}

impl FimComplete {
    pub fn new(client: Arc<Client>, startup_model: String) -> Self {
        Self {
            client,
            startup_model,
        }
    }
}

impl Tool for FimComplete {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        "Generate a DeepSeek fill-in-the-middle completion between exact markers in a file. Returns the completed text and edit arguments for applying it."
    }

    fn schema_json(&self) -> &str {
        SCHEMA
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: Args = unmarshal_strict(NAME, raw, FIELDS)?;
            if args.path.is_empty() {
                return Err(missing_field(NAME, "path", raw, FIELDS));
            }
            if args.before_marker.is_empty() {
                return Err(missing_field(NAME, "before_marker", raw, FIELDS));
            }
            check_allowed(ctx)?;
            let (target, permit) = authorize_read(ctx, Path::new(&args.path)).await?;
            check_allowed(ctx)?;
            permit.verify()?;
            let (file, _) = target.open_read_verified()?;
            let mut reader = file.take(INPUT_BYTES + 1);
            let mut bytes = Vec::new();
            reader
                .read_to_end(&mut bytes)
                .map_err(|error| ToolError::Execution(format!("{NAME}: read failed: {error}")))?;
            if bytes.len() as u64 > INPUT_BYTES {
                return Err(ToolError::Execution(format!("{NAME}: input exceeds 1 MiB")));
            }
            if bytes.contains(&0) {
                return Err(ToolError::Execution(format!("{NAME}: binary input")));
            }
            let content = String::from_utf8(bytes)
                .map_err(|_| ToolError::Execution(format!("{NAME}: input is not UTF-8 text")))?;

            let before_start = unique_marker(&content, &args.before_marker, "before_marker")?;
            let before_end = before_start + args.before_marker.len();
            let remaining = &content[before_end..];
            let (end, suffix) = if args.after_marker.is_empty() {
                (content.len(), "")
            } else {
                let after_start = unique_marker(remaining, &args.after_marker, "after_marker")?;
                let start = before_end + after_start;
                (start + args.after_marker.len(), &content[start..])
            };
            let request = FimRequest {
                model: self.startup_model.clone(),
                prompt: content[..before_end].into(),
                suffix: suffix.into(),
                max_tokens: if args.max_tokens <= 0 {
                    256
                } else {
                    args.max_tokens.min(2048)
                },
                ..Default::default()
            };
            check_allowed(ctx)?;
            permit.verify()?;
            let cancel = RequestCancel::new(ctx);
            let response = self
                .client
                .fim(&request, &mut cancel.receiver())
                .await
                .map_err(|error| provider_error(ctx, NAME, error))?;
            check_cancelled(ctx)?;
            let choice = response.choices.first().ok_or_else(|| {
                ToolError::Execution(format!("{NAME}: provider returned no choices"))
            })?;
            let completion = &choice.text;
            let usage = response.usage;
            let mut result = format!(
                "=== FIM completion for {} ===\n(usage: prompt {}, completion {}, cache hit {} / miss {})\n\n{completion}\n\n",
                args.path,
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.prompt_cache_hit_tokens,
                usage.prompt_cache_miss_tokens,
            );
            let old = &content[before_start..end];
            let new = format!("{}{completion}{}", args.before_marker, args.after_marker);
            if old == new {
                result.push_str("No edit is needed.");
            } else {
                let edit = serde_json::json!({"path":args.path,"old_string":old,"new_string":new});
                result.push_str("Call edit with these arguments to apply the completion:\n");
                result.push_str(&edit.to_string());
            }
            Ok(result)
        })
    }
}

fn check_allowed(ctx: &ExecContext) -> Result<(), ToolError> {
    check_cancelled(ctx)?;
    if ctx.workflow() == Workflow::PlanAnalyze {
        return Err(PermissionError::denied("plan mode: fim_complete is not allowed").into());
    }
    Ok(())
}

fn unique_marker(text: &str, marker: &str, label: &str) -> Result<usize, ToolError> {
    let missing_or_duplicate = || {
        ToolError::InvalidArgs(format!(
            "{NAME}: {label} must occur exactly once in its search range"
        ))
    };
    let first = text.find(marker).ok_or_else(missing_or_duplicate)?;
    let next_byte = first + marker.chars().next().expect("non-empty marker").len_utf8();
    if text[next_byte..].contains(marker) {
        return Err(missing_or_duplicate());
    }
    Ok(first)
}
