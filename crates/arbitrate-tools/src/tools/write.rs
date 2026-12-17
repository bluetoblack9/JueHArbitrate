//! New-file creation and observation-guarded whole-file writes.

use std::sync::Arc;

use arbitrate_state::checkpoint::{ChangeKind, CheckpointManager};
use serde::Deserialize;

use super::file_query::check_cancelled;
use super::session_tasks::SessionTasks;
use super::snapshotter::{
    CheckpointSlot, CheckpointSource, ExistingFile, FileChange, approve_change,
};
use crate::cancel::ExecContext;
use crate::fsobserve::{Status, Store, explain};
use crate::permission::{Action, Display, Kind};
use crate::registry::{Tool, ToolError, ToolFuture, missing_field, unmarshal_strict};

const SCHEMA: &str = r#"{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"],"additionalProperties":false}"#;
const FIELDS: &[&str] = &["path", "content"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    #[serde(default)]
    path: String,
    content: Option<String>,
}

pub struct WriteFile {
    store: Arc<Store>,
    checkpoint: CheckpointSource,
    tasks: Arc<SessionTasks>,
}

impl WriteFile {
    pub fn new(store: Arc<Store>, checkpoint: Option<Arc<CheckpointManager>>) -> Self {
        Self {
            store,
            checkpoint: CheckpointSource::Static(checkpoint),
            tasks: Arc::default(),
        }
    }

    pub fn with_checkpoint_slot(mut self, slot: CheckpointSlot) -> Self {
        self.checkpoint = CheckpointSource::Dynamic(slot);
        self
    }

    pub(super) fn with_session_tasks(mut self, tasks: Arc<SessionTasks>) -> Self {
        self.tasks = tasks;
        self
    }

    async fn run(&self, ctx: &ExecContext, raw: &str) -> Result<String, ToolError> {
        let args: Args = unmarshal_strict("write", raw, FIELDS)?;
        if args.path.is_empty() {
            return Err(missing_field("write", "path", raw, FIELDS));
        }
        let content = args
            .content
            .ok_or_else(|| missing_field("write", "content", raw, FIELDS))?;
        check_cancelled(ctx)?;
        let target = ctx.policy().prepare_path(&args.path)?;
        let preview = ctx.policy().preflight_file_change(&target)?;
        let action = Action {
            kind: Kind::Write,
            path: None,
            command: None,
            read_only: false,
            display: Display::default(),
        };
        let permit = approve_change(ctx, &target, &action, &preview).await?;
        let observation = self.store.plan(target.physical());
        if !observation.guarded {
            return Err(ToolError::Execution(
                "write: target is not a regular file".into(),
            ));
        }
        if observation.status != Status::Ok {
            return Err(ToolError::Execution(explain(
                observation.status,
                target.physical(),
            )));
        }
        let existing = if observation.exists {
            let (file, identity) = target.open_read_verified()?;
            target.verify_write_handle(&file)?;
            if !observation.matches_file(&file) {
                return Err(ToolError::Execution(explain(
                    Status::Stale,
                    target.physical(),
                )));
            }
            Some(ExistingFile {
                file,
                identity,
                observation: Some(observation),
                preview: None,
            })
        } else {
            None
        };
        let mut result = format!(
            "wrote {} ({} bytes)",
            target.physical().display(),
            content.len()
        );
        let change = FileChange {
            target,
            permit,
            kind: ChangeKind::Write,
            existing,
            after: content.into_bytes(),
        };
        if let Some(warning) = change
            .perform(
                ctx,
                self.store.clone(),
                self.checkpoint.current(),
                &self.tasks,
            )
            .await?
        {
            result.push('\n');
            result.push_str(&warning);
        }
        Ok(result)
    }
}

impl Tool for WriteFile {
    fn name(&self) -> &str {
        "write"
    }
    fn description(&self) -> &str {
        "Create a file or replace the complete contents of a fully observed file."
    }
    fn schema_json(&self) -> &str {
        SCHEMA
    }
    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(self.run(ctx, raw))
    }
}
