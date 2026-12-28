use arbitrate_core::types::Message;
use arbitrate_deepseek::{Client, wire::ChatRequest};
use arbitrate_tools::cancel::CancelSignal;
use serde_json::{Map, Value};
use std::sync::Arc;
use tokio::sync::watch;

use super::{Decomposer, Task, report::truncate};

/// Converts the model's stand-alone planning response into independent work items.
pub struct DeepSeekDecomposer {
    client: Arc<Client>,
    model: String,
}

impl DeepSeekDecomposer {
    pub fn new(client: Arc<Client>, model: String) -> Self {
        Self { client, model }
    }
}

impl Decomposer for DeepSeekDecomposer {
    async fn decompose(
        &self,
        goal: &str,
        max: usize,
        cancel: &CancelSignal,
    ) -> Result<Vec<Task>, String> {
        let system = format!(
            r#"You are the planner for an autonomous, unattended coding run.
Decompose the user's goal into AT MOST {max} INDEPENDENT, scoped tasks. Each task
is handed to a separate worker running in its own isolated git worktree, with
NO coordination between workers — so prefer tasks that touch disjoint files and
don't depend on each other's output.

Output ONLY a JSON array, no prose and no code fences:
[{{"title": "<short label>", "prompt": "<self-contained instruction for one worker>"}}]

Rules:
- Fewer, well-scoped, non-overlapping tasks beat many entangled ones.
- If the goal is a single unit of work, return exactly one task.
- Each "prompt" must be self-contained: the worker sees only it, not the others."#
        );
        let request = ChatRequest {
            model: self.model.clone(),
            messages: vec![
                Message {
                    role: "system".into(),
                    content: system,
                    ..Message::default()
                },
                Message {
                    role: "user".into(),
                    content: goal.into(),
                    ..Message::default()
                },
            ],
            ..ChatRequest::default()
        };
        let (_keep_open, mut watch) = watch::channel(false);
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("decomposer request canceled".into()),
            response = self.client.chat(&request, &mut watch) => response.map_err(|error| error.to_string())?,
        };
        let choice = response
            .choices
            .first()
            .ok_or("decomposer returned no choices")?;
        parse_tasks(&choice.message.content, max)
    }
}

fn parse_tasks(content: &str, max: usize) -> Result<Vec<Task>, String> {
    let array = match content.find('[').zip(content.rfind(']')) {
        Some((start, end)) if start < end => &content[start..=end],
        _ => return Err("decomposer reply has no JSON array".into()),
    };
    let items: Vec<Option<Map<String, Value>>> = serde_json::from_str(array)
        .map_err(|error| format!("decomposer reply not valid JSON: {error}"))?;
    let mut tasks = Vec::with_capacity(items.len().min(max));
    for fields in items.iter().flatten() {
        let prompt = field(fields, "prompt")?;
        let title = field(fields, "title")?;
        if prompt.is_empty() || tasks.len() >= max {
            continue;
        }
        let title = if title.is_empty() {
            truncate(prompt.split('\n').next().unwrap_or_default(), 60)
        } else {
            title
        };
        tasks.push(Task {
            id: format!("task-{}", tasks.len() + 1),
            title: title.into(),
            prompt: prompt.into(),
        });
    }
    Ok(tasks)
}

fn field<'a>(fields: &'a Map<String, Value>, name: &str) -> Result<&'a str, String> {
    match fields.get(name) {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(value)) => Ok(value.trim()),
        Some(_) => Err(format!(
            "decomposer reply not valid JSON: {name} must be a string"
        )),
    }
}
