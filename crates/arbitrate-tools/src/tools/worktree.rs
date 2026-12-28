//! Model-facing wrappers around managed worktree operations.

use std::{
    collections::BTreeSet,
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use serde::Deserialize;

use super::session_tasks::SessionTasks;

use crate::{
    cancel::{CancelSource, ExecContext},
    permission::{Action, Display, Kind, PermissionError, Workflow},
    registry::{PlanAnalyzeDecision, Tool, ToolError, ToolFuture, missing_field, unmarshal_strict},
    worktree::{Cleanup, CommitEvidence, Manager, Worktree},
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

/// Explicit worktrees created through one child session's tools.
#[derive(Default)]
pub struct OwnedWorktrees(Mutex<BTreeSet<PathBuf>>);

/// An authorized checkout held for the duration of a foreground child task.
/// If abandoned, the manager retains its protection until session shutdown.
pub struct IsolationWorktree {
    manager: Arc<Manager>,
    tree: Worktree,
    owner: Arc<()>,
}

impl IsolationWorktree {
    pub async fn create(manager: Arc<Manager>, ctx: &ExecContext) -> Result<Self, ToolError> {
        check_workflow(ctx)?;
        let mut action = enter_action("", "");
        action.command = Some(
            "automatic branch from HEAD for child agent; keep changes and remove clean checkout after the task"
                .into(),
        );
        let permit = authorize(ctx, &action).await?;
        let (source, signal) = CancelSource::new();
        let owner = Arc::new(());
        let operation = manager.create_authorized("", "", &signal, &permit, Some(&owner));
        let (result, _) = run_to_completion(ctx, &source, operation).await;
        let tree = result.map_err(|error| {
            if ctx.is_cancelled() {
                ToolError::Cancelled(error)
            } else if let Err(denial) = permit.verify() {
                if error == denial.to_string() {
                    denial.into()
                } else {
                    ToolError::from(denial).with_note(error)
                }
            } else {
                ToolError::Execution(error)
            }
        })?;
        Ok(Self {
            manager,
            tree,
            owner,
        })
    }

    pub fn path(&self) -> &Path {
        &self.tree.path
    }

    pub fn branch(&self) -> &str {
        &self.tree.branch
    }

    pub async fn settle(self) -> Result<Cleanup, String> {
        let (_source, signal) = CancelSource::new();
        self.manager
            .settle_isolation(&self.tree.path, &self.owner, &signal)
            .await
    }

    /// Collects commit evidence using this checkout's current owner lease.
    pub async fn commit(
        &self,
        title: &str,
        cancel: &crate::cancel::CancelSignal,
    ) -> Result<CommitEvidence, String> {
        self.manager
            .commit_isolation(&self.tree, &self.owner, title, cancel)
            .await
    }

    /// Releases the active checkout lease and leaves the checkout registered for review.
    pub fn release(self) -> Result<(), String> {
        self.manager.release_isolation(&self.tree, &self.owner)
    }
}

pub struct EnterWorktree {
    manager: Arc<Manager>,
    tasks: Arc<SessionTasks>,
    owned: Option<Arc<OwnedWorktrees>>,
}

impl EnterWorktree {
    pub fn new(manager: Arc<Manager>) -> Self {
        Self {
            manager,
            tasks: Arc::new(SessionTasks::default()),
            owned: None,
        }
    }

    pub(super) fn with_session_tasks(mut self, tasks: Arc<SessionTasks>) -> Self {
        self.tasks = tasks;
        self
    }

    pub fn with_owned_worktrees(mut self, owned: Arc<OwnedWorktrees>) -> Self {
        self.owned = Some(owned);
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
            let action = enter_action(&args.branch, &args.base);
            let permit = authorize(ctx, &action).await?;
            let manager = self.manager.clone();
            let owned = self.owned.clone();
            self.tasks
                .run_async(
                    ENTER,
                    ctx,
                    move |ctx| async move {
                        let (source, cancel) = CancelSource::new();
                        let operation = manager.create_authorized(
                            &args.branch,
                            &args.base,
                            &cancel,
                            &permit,
                            None,
                        );
                        let (result, interrupted) =
                            run_to_completion(&ctx, &source, operation).await;
                        if let (Ok(tree), Some(owned)) = (&result, owned) {
                            owned.0.lock().unwrap().insert(tree.path.clone());
                        }
                        if interrupted {
                            return Err(cancelled());
                        }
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
    owned: Option<Arc<OwnedWorktrees>>,
}

impl ExitWorktree {
    pub fn new(manager: Arc<Manager>) -> Self {
        Self {
            manager,
            tasks: Arc::new(SessionTasks::default()),
            owned: None,
        }
    }

    pub(super) fn with_session_tasks(mut self, tasks: Arc<SessionTasks>) -> Self {
        self.tasks = tasks;
        self
    }

    pub fn with_owned_worktrees(mut self, owned: Arc<OwnedWorktrees>) -> Self {
        self.owned = Some(owned);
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
            let target = if let Some(owned) = &self.owned {
                let no_parent_dir = path.is_absolute()
                    && !path
                        .components()
                        .any(|c| c == std::path::Component::ParentDir);
                let leaf: PathBuf = path.components().collect();
                let valid_leaf =
                    no_parent_dir && std::fs::symlink_metadata(&leaf).is_ok_and(|m| m.is_dir());
                let resolved = valid_leaf
                    .then(|| {
                        std::fs::canonicalize(&leaf)
                            .map(|p| arbitrate_core::paths::normalize_canonical_path(&p))
                            .ok()
                    })
                    .flatten();
                let matched = {
                    let set = owned.0.lock().unwrap();
                    resolved.and_then(|canonical| set.get(&canonical).cloned())
                };
                let Some(canonical) = matched else {
                    return Err(PermissionError::denied(
                        "child agent can only exit worktrees it explicitly created",
                    )
                    .into());
                };
                canonical
            } else {
                path.to_owned()
            };
            let action = Action {
                kind,
                path: Some(target.clone()),
                command: Some(strategy.into()),
                read_only: false,
                display: Display::default(),
            };
            let permit = authorize(ctx, &action).await?;
            let manager = self.manager.clone();
            let owned = self.owned.clone();
            self.tasks
                .run_async(
                    EXIT,
                    ctx,
                    move |ctx| async move {
                        let (source, cancel) = CancelSource::new();
                        let operation =
                            manager.cleanup_authorized(&target, strategy, &cancel, &permit);
                        let (result, interrupted) = run_to_completion(&ctx, &source, operation).await;
                        if let Some(owned) = owned
                            && matches!(&result, Ok(Cleanup::Cleaned | Cleanup::Discarded { .. }))
                        {
                            owned.0.lock().unwrap().remove(&target);
                        }
                        if interrupted {
                            return Err(cancelled());
                        }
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

fn enter_action(branch: &str, base: &str) -> Action {
    let branch = if branch.is_empty() {
        "automatic"
    } else {
        branch
    };
    let base = if base.is_empty() { "HEAD" } else { base };
    Action {
        kind: Kind::EnterWorktree,
        path: None,
        command: Some(format!("branch={branch}, base={base}")),
        read_only: false,
        display: Display::default(),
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

async fn run_to_completion<T>(
    ctx: &ExecContext,
    source: &CancelSource,
    operation: impl Future<Output = T>,
) -> (T, bool) {
    tokio::pin!(operation);
    tokio::select! {
        biased;
        () = ctx.cancelled() => {
            source.cancel();
            (operation.await, true)
        }
        result = &mut operation => (result, false),
    }
}

fn cancelled() -> ToolError {
    ToolError::Cancelled("worktree operation".into())
}
