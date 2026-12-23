//! Model-facing wrappers around managed worktree operations.

use std::{future::Future, path::Path, sync::Arc};

use serde::Deserialize;

use super::session_tasks::SessionTasks;

use crate::{
    cancel::{CancelSource, ExecContext},
    permission::{Action, Display, Kind, PermissionError, Workflow},
    registry::{PlanAnalyzeDecision, Tool, ToolError, ToolFuture, missing_field, unmarshal_strict},
    worktree::{Cleanup, Manager},
};

pub(crate) const ENTER: &str = "enter_worktree";
pub(crate) const EXIT: &str = "exit_worktree";
const ANALYZE_DENIAL: &str = "worktree changes are unavailable during plan analysis";

const ENTER_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "branch": {"type": "string", "description": "New branch name. Defaults to arbitrate/wt/<id>."},
    "base": {"type": "string", "description": "Base commit, branch, or tag. Defaults to HEAD."}
  },
  "additionalProperties": false
}"#;

const EXIT_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "path": {"type": "string", "description": "Absolute managed worktree path returned by enter_worktree."},
    "if_dirty": {"type": "string", "enum": ["keep", "discard"], "description": "Keep changes (default), or rescue them before removing the worktree."}
  },
  "required": ["path"],
  "additionalProperties": false
}"#;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct EnterArgs {
    branch: String,
    base: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ExitArgs {
    path: String,
    if_dirty: String,
}

pub struct EnterWorktree {
    manager: Arc<Manager>,
    tasks: Arc<SessionTasks>,
}

impl EnterWorktree {
    pub fn new(manager: Arc<Manager>) -> Self {
        Self {
            manager,
            tasks: Arc::new(SessionTasks::default()),
        }
    }

    pub(super) fn with_session_tasks(mut self, tasks: Arc<SessionTasks>) -> Self {
        self.tasks = tasks;
        self
    }
}

impl Tool for EnterWorktree {
    fn name(&self) -> &str {
        ENTER
    }

    fn description(&self) -> &str {
        "Create a managed Git worktree on a new branch and return its absolute path, branch and base commit. The session's working directory stays the same."
    }

    fn schema_json(&self) -> &str {
        ENTER_SCHEMA
    }

    fn plan_analyze_check(&self, _: &str) -> PlanAnalyzeDecision {
        analyze_denial()
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            check_workflow(ctx)?;
            let args: EnterArgs = unmarshal_strict(ENTER, raw, &["branch", "base"])?;
            let action = Action {
                kind: Kind::EnterWorktree,
                path: None,
                command: Some(format!(
                    "branch={}, base={}",
                    if args.branch.is_empty() {
                        "automatic"
                    } else {
                        &args.branch
                    },
                    if args.base.is_empty() {
                        "HEAD"
                    } else {
                        &args.base
                    }
                )),
                read_only: false,
                display: Display::default(),
            };
            let permit = authorize(ctx, &action).await?;
            let manager = self.manager.clone();
            self.tasks
                .run_async(
                    ENTER,
                    ctx,
                    move |ctx| async move {
                        let (source, cancel) = CancelSource::new();
                        let operation =
                            manager.create_authorized(&args.branch, &args.base, &cancel, &permit);
                        let result = run(&ctx, &source, operation).await?;
                        Ok(match result {
                            Ok(tree) => format!(
                                "[worktree: created path={} branch={} base={}]",
                                tree.path.display(),
                                tree.branch,
                                tree.base
                            ),
                            Err(error) => format!("[worktree: failed reason=create_error] {error}"),
                        })
                    },
                    Clone::clone,
                )
                .await
        })
    }
}

pub struct ExitWorktree {
    manager: Arc<Manager>,
    tasks: Arc<SessionTasks>,
}

impl ExitWorktree {
    pub fn new(manager: Arc<Manager>) -> Self {
        Self {
            manager,
            tasks: Arc::new(SessionTasks::default()),
        }
    }

    pub(super) fn with_session_tasks(mut self, tasks: Arc<SessionTasks>) -> Self {
        self.tasks = tasks;
        self
    }
}

impl Tool for ExitWorktree {
    fn name(&self) -> &str {
        EXIT
    }

    fn description(&self) -> &str {
        "Remove a clean managed worktree. For dirty worktrees, keep them by default or explicitly discard after storing a rescue copy recoverable for about 48 hours. Git-ignored files do not count as changes and may be removed without rescue."
    }

    fn schema_json(&self) -> &str {
        EXIT_SCHEMA
    }

    fn plan_analyze_check(&self, _: &str) -> PlanAnalyzeDecision {
        analyze_denial()
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            check_workflow(ctx)?;
            const FIELDS: &[&str] = &["path", "if_dirty"];
            let args: ExitArgs = unmarshal_strict(EXIT, raw, FIELDS)?;
            if args.path.trim().is_empty() {
                return Err(missing_field(EXIT, "path", raw, FIELDS));
            }
            let (kind, strategy) = match args.if_dirty.as_str() {
                "" | "keep" => (Kind::ExitWorktree, "keep"),
                "discard" => (Kind::DiscardWorktree, "discard"),
                other => {
                    return Ok(format!(
                        "[worktree: failed reason=cleanup_error] invalid if_dirty {other:?}, expected keep or discard"
                    ));
                }
            };
            let path = Path::new(&args.path);
            let action = Action {
                kind,
                path: Some(path.to_owned()),
                command: Some(strategy.into()),
                read_only: false,
                display: Display::default(),
            };
            let permit = authorize(ctx, &action).await?;
            let manager = self.manager.clone();
            self.tasks
                .run_async(
                    EXIT,
                    ctx,
                    move |ctx| async move {
                        let (source, cancel) = CancelSource::new();
                        let operation =
                            manager.cleanup_authorized(Path::new(&args.path), strategy, &cancel, &permit);
                        let result = run(&ctx, &source, operation).await?;
                        Ok(match result {
                            Ok(Cleanup::Cleaned) => "[worktree: cleaned]".into(),
                            Ok(Cleanup::Kept { path, branch, changes }) => format!(
                                "[worktree: kept path={} branch={branch} changes={changes}]",
                                path.display()
                            ),
                            Ok(Cleanup::Discarded { changes, rescue }) => {
                                format!("[worktree: discarded changes={changes}] rescue stash at {rescue}")
                            }
                            Err(error) => format!("[worktree: failed reason=cleanup_error] {error}"),
                        })
                    },
                    Clone::clone,
                )
                .await
        })
    }
}

fn analyze_denial() -> PlanAnalyzeDecision {
    PlanAnalyzeDecision::Deny {
        reason: ANALYZE_DENIAL.into(),
        hint: None,
    }
}

fn check_workflow(ctx: &ExecContext) -> Result<(), ToolError> {
    if ctx.workflow() == Workflow::PlanAnalyze {
        return Err(PermissionError::denied(ANALYZE_DENIAL).into());
    }
    Ok(())
}

async fn authorize(
    ctx: &ExecContext,
    action: &Action,
) -> Result<crate::permission::EffectPermit, ToolError> {
    tokio::select! {
        biased;
        () = ctx.cancelled() => Err(cancelled()),
        result = ctx.policy().authorize_effect(action) => result.map_err(Into::into),
    }
}

async fn run<T>(
    ctx: &ExecContext,
    source: &CancelSource,
    operation: impl Future<Output = T>,
) -> Result<T, ToolError> {
    tokio::pin!(operation);
    tokio::select! {
        biased;
        () = ctx.cancelled() => {
            source.cancel();
            operation.await;
            Err(cancelled())
        }
        result = &mut operation => Ok(result),
    }
}

fn cancelled() -> ToolError {
    ToolError::Cancelled("worktree operation".into())
}
