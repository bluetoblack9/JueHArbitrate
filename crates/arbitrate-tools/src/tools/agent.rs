//! Foreground child-task tool.

use std::sync::Arc;

use serde::Deserialize;

use super::session_tasks::SessionTasks;
use crate::{
    cancel::ExecContext,
    permission::{PermissionError, Workflow},
    registry::{
        PlanAnalyzeDecision, Tool, ToolError, ToolFuture, floor_char_boundary, unmarshal_strict,
    },
    spawner::{
        AgentSpawner, DESCRIPTION_BYTES, FIELDS, GENERAL_PURPOSE, Isolation, NAME, ResolveError,
        SpawnRequest, Templates, format_failed, validate_input,
    },
};

const DESCRIPTION: &str = "Launch a child agent with its own context to perform a focused task and return a summary. Provide a self-contained prompt. Use for parallel research or implementation, or for a specialized analysis pass. Child usage is included in the session total. Up to three children can run at once.";

const SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "description": {
      "type": "string",
      "description": "Short (3-5 word) description of the task."
    },
    "prompt": {
      "type": "string",
      "description": "A self-contained task briefing. The child does not see the parent conversation."
    },
    "subagent_type": {
      "type": "string",
      "enum": TYPE_ENUM,
      "description": TYPE_DESCRIPTION
    },
    "isolation": {
      "type": "string",
      "enum": ["none", "worktree"],
      "description": "none (default) runs in the parent's working directory. worktree creates a temporary Git worktree; a clean checkout is removed automatically and changes are kept for review."
    },
    "provider": {
      "type": "string",
      "enum": ["deepseek", "glm", "opencode"],
      "description": "Optional backend. A named provider requires its own API key. Omit both provider and model to inherit the parent route."
    },
    "model": {
      "type": "string",
      "description": "Optional model ID. A provider without a model selects its default. A model without a provider determines the provider."
    }
  },
  "required": ["description", "prompt"],
  "additionalProperties": false
}"#;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Arguments {
    description: String,
    prompt: String,
    subagent_type: String,
    isolation: String,
    provider: String,
    model: String,
}

pub struct AgentTool {
    templates: Templates,
    spawner: Arc<dyn AgentSpawner>,
    description: String,
    schema: String,
    tasks: Arc<SessionTasks>,
}

impl AgentTool {
    pub fn new(templates: Templates, spawner: Arc<dyn AgentSpawner>) -> Self {
        let definitions = templates.definitions().list();
        let names: Vec<&str> = definitions.iter().map(|def| def.name.as_str()).collect();
        let descriptions = definitions
            .iter()
            .map(|def| {
                let text = &def.description;
                match text.char_indices().nth(200) {
                    Some((cut, _)) => format!("{}: {}…", def.name, &text[..cut]),
                    None => format!("{}: {text}", def.name),
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let name_enum = serde_json::to_string(&names).expect("string array serialization");
        let type_description = serde_json::to_string(&descriptions).expect("string serialization");
        let (prefix, after_enum) = SCHEMA.split_once("TYPE_ENUM").expect("type enum slot");
        let (between, suffix) = after_enum
            .split_once("TYPE_DESCRIPTION")
            .expect("type description slot");
        let schema = format!("{prefix}{name_enum}{between}{type_description}{suffix}");
        let description = format!(
            "{DESCRIPTION} Available subagent types: {}.",
            names.join(", ")
        );
        Self {
            templates,
            spawner,
            description,
            schema,
            tasks: Arc::new(SessionTasks::default()),
        }
    }

    pub(super) fn with_session_tasks(mut self, tasks: Arc<SessionTasks>) -> Self {
        self.tasks = tasks;
        self
    }
}

impl Tool for AgentTool {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn schema_json(&self) -> &str {
        &self.schema
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn plan_analyze_check(&self, raw: &str) -> PlanAnalyzeDecision {
        let result =
            parse(raw).and_then(|request| self.templates.validate(Workflow::PlanAnalyze, &request));
        match result {
            Ok(()) => PlanAnalyzeDecision::Allow,
            Err(ResolveError::Tool(ToolError::PermissionDenied(PermissionError::Denied(
                reason,
            )))) => PlanAnalyzeDecision::Deny { reason, hint: None },
            Err(_) => PlanAnalyzeDecision::DelegateToToolCheck,
        }
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            let request = match parse(raw).and_then(|request| {
                self.templates.validate(ctx.workflow(), &request)?;
                Ok(request)
            }) {
                Ok(request) => request,
                Err(ResolveError::Tool(error)) => return Err(error),
                Err(ResolveError::Failure { reason, hint }) => {
                    return Ok(format_failed("", reason, &hint));
                }
            };
            let spawner = self.spawner.clone();
            let result = self
                .tasks
                .run_async(
                    NAME,
                    ctx,
                    move |ctx| async move { spawner.spawn(ctx, request).await },
                    |result| format!("subagent {} {:?}", result.subagent_id, result.status),
                )
                .await?;
            Ok(result.output)
        })
    }
}

fn parse(raw: &str) -> Result<SpawnRequest, ResolveError> {
    let args: Arguments = unmarshal_strict(NAME, raw, FIELDS).map_err(ResolveError::Tool)?;
    validate_input(&args.description, &args.prompt, raw)?;
    let isolation = match args.isolation.as_str() {
        "" | "none" => Isolation::None,
        "worktree" => Isolation::Worktree,
        other => {
            return Err(ResolveError::Failure {
                reason: "spawn_error",
                hint: format!("isolation must be one of: none, worktree (got {other})"),
            });
        }
    };
    let description = if args.description.len() > DESCRIPTION_BYTES {
        let end = floor_char_boundary(&args.description, DESCRIPTION_BYTES);
        format!("{}…(truncated)", &args.description[..end])
    } else {
        args.description
    };
    Ok(SpawnRequest {
        description,
        prompt: args.prompt,
        agent_type: if args.subagent_type.is_empty() {
            GENERAL_PURPOSE.into()
        } else {
            args.subagent_type
        },
        isolation,
        provider: args.provider,
        model: args.model,
        parent_turn: 0,
    })
}
