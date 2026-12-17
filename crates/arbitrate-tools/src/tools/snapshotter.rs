use std::fs::File;
use std::io::{Read, Seek, Write};
use std::sync::{Arc, RwLock};

use arbitrate_state::checkpoint::{
    ActionSummary, ChangeKind, CheckpointError, CheckpointManager, SnapshotBinding, SnapshotCapture,
};

pub type CheckpointSlot = Arc<RwLock<Option<Arc<CheckpointManager>>>>;

pub(super) enum CheckpointSource {
    Static(Option<Arc<CheckpointManager>>),
    Dynamic(CheckpointSlot),
}

impl CheckpointSource {
    pub(super) fn current(&self) -> Option<Arc<CheckpointManager>> {
        match self {
            Self::Static(manager) => manager.clone(),
            Self::Dynamic(slot) => slot.read().unwrap_or_else(|e| e.into_inner()).clone(),
        }
    }
}

use super::file_query::check_cancelled;
use super::session_tasks::SessionTasks;
use crate::cancel::ExecContext;
use crate::fsobserve::{Decision, Store, Token};
use crate::permission::{
    Action, CreateFileError, EffectPermit, FileIdentity, PreparedCreate, PreparedTarget,
};
use crate::registry::ToolError;

pub(super) fn git_checkpoint(
    manager: Option<&CheckpointManager>,
    ctx: &ExecContext,
    permit: &EffectPermit,
    summary: &ActionSummary,
) {
    if let Some(manager) = manager {
        manager.maybe_create_git_gated(summary, || !ctx.is_cancelled() && permit.verify().is_ok());
    }
}

pub(super) struct ExistingFile {
    pub file: File,
    pub identity: FileIdentity,
    pub observation: Option<Decision>,
    pub preview: Option<Vec<u8>>,
}

pub(super) struct FileChange {
    pub target: PreparedTarget,
    pub permit: EffectPermit,
    pub kind: ChangeKind,
    pub existing: Option<ExistingFile>,
    pub after: Vec<u8>,
}

pub(super) async fn approve_change(
    ctx: &ExecContext,
    target: &PreparedTarget,
    action: &Action,
    preview: &EffectPermit,
) -> Result<EffectPermit, ToolError> {
    check_cancelled(ctx)?;
    let request = ctx.policy().approve_file_change(target, action, preview);
    let permit = if let Some(cancel) = ctx.cancel() {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ToolError::Cancelled("waiting for file approval".into())),
            result = request => result?,
        }
    } else {
        request.await?
    };
    check_cancelled(ctx)?;
    Ok(permit)
}

impl FileChange {
    pub(super) async fn perform(
        self,
        ctx: &ExecContext,
        store: Arc<Store>,
        manager: Option<Arc<CheckpointManager>>,
        tasks: &SessionTasks,
    ) -> Result<Option<String>, ToolError> {
        let tool = match self.kind {
            ChangeKind::Edit => "edit",
            ChangeKind::Write => "write",
            ChangeKind::MutatingBash => unreachable!("file change kind"),
        };
        let path = self.target.physical().to_owned();
        tasks
            .run(
                tool,
                ctx,
                move |ctx| self.run(ctx, &store, manager.as_deref()),
                move |warning| match warning {
                    Some(warning) => format!("{} written. {warning}", path.display()),
                    None => format!("{} written", path.display()),
                },
            )
            .await
    }

    fn gate(&self, ctx: &ExecContext) -> Result<(), ToolError> {
        check_cancelled(ctx)?;
        self.permit.verify()?;
        Ok(())
    }

    fn run(
        self,
        ctx: &ExecContext,
        store: &Store,
        manager: Option<&CheckpointManager>,
    ) -> Result<Option<String>, ToolError> {
        let tool = match self.kind {
            ChangeKind::Edit => "edit",
            ChangeKind::Write => "write",
            ChangeKind::MutatingBash => unreachable!("file change kind"),
        };
        self.gate(ctx)?;
        git_checkpoint(
            manager,
            ctx,
            &self.permit,
            &ActionSummary {
                kind: self.kind,
                label: format!("{tool} {}", self.target.physical().display()),
            },
        );
        self.gate(ctx)?;

        let mut create = None;
        let capture = if let Some(manager) = manager {
            let result = manager.capture_for_write(
                self.target.physical(),
                tool,
                "",
                || self.gate(ctx).is_ok(),
                || self.bind(&mut create),
            );
            match result {
                Ok(capture) => capture,
                Err(error) => {
                    self.gate(ctx)?;
                    return Err(ToolError::Execution(format!(
                        "{tool}: checkpoint capture: {error}"
                    )));
                }
            }
        } else {
            SnapshotCapture::Skipped
        };
        self.write_captured(ctx, store, manager, capture, create)
    }

    fn bind(
        &self,
        create: &mut Option<PreparedCreate>,
    ) -> Result<SnapshotBinding, CheckpointError> {
        let invalid = |_| CheckpointError::InvalidTarget(self.target.physical().into());
        if let Some(existing) = &self.existing {
            Ok(SnapshotBinding {
                parent: self.target.parent_handle().map_err(invalid)?,
                existing: Some(existing.file.try_clone()?),
                preview: existing.preview.clone(),
            })
        } else {
            let parent = self
                .target
                .prepare_create_parent(&self.permit)
                .map_err(invalid)?;
            let handle = parent.handle().map_err(invalid)?;
            *create = Some(parent);
            Ok(SnapshotBinding {
                parent: handle,
                existing: None,
                preview: None,
            })
        }
    }

    fn write_captured(
        &self,
        ctx: &ExecContext,
        store: &Store,
        manager: Option<&CheckpointManager>,
        capture: SnapshotCapture,
        create: Option<PreparedCreate>,
    ) -> Result<Option<String>, ToolError> {
        let mut started = false;
        let mut collision = false;
        let result = (|| {
            self.gate(ctx)?;
            let mut file = if let Some(existing) = &self.existing {
                let mut file = if let Some(preview) = &existing.preview {
                    let mut file = self
                        .target
                        .open_edit_existing_verified(&existing.identity)?;
                    let mut current = Vec::new();
                    (&mut file)
                        .take(preview.len().saturating_add(1) as u64)
                        .read_to_end(&mut current)
                        .map_err(file_error)?;
                    if &current != preview {
                        return Err(ToolError::Execution(
                            "edit: file contents changed after preview".into(),
                        ));
                    }
                    file
                } else {
                    self.target
                        .open_write_existing_verified(&existing.identity)?
                };
                if existing
                    .observation
                    .is_some_and(|proof| !proof.matches_file(&file))
                {
                    return Err(ToolError::Execution(
                        "write: file changed after observation".into(),
                    ));
                }
                self.target.verify_write_handle(&file)?;
                self.gate(ctx)?;
                file.rewind().map_err(file_error)?;
                started = true;
                file
            } else {
                let parent = match create {
                    Some(parent) => parent,
                    None => self.target.prepare_create_parent(&self.permit)?,
                };
                self.gate(ctx)?;
                started = true;
                match parent.create(&self.permit) {
                    Ok(file) => file,
                    Err(CreateFileError::AlreadyExists(_)) => {
                        collision = true;
                        return Err(ToolError::Execution(
                            "write: target appeared after approval; read it before overwriting"
                                .into(),
                        ));
                    }
                    Err(CreateFileError::Other(error)) => return Err(error.into()),
                    Err(CreateFileError::NotCreated(error)) => {
                        started = false;
                        return Err(error.into());
                    }
                }
            };
            file.write_all(&self.after).map_err(file_error)?;
            file.set_len(self.after.len() as u64).map_err(file_error)?;
            Ok(file)
        })();
        match result {
            Ok(file) => {
                if let Ok(token) = Token::from_file(&file) {
                    store.observe_token(self.target.physical(), token);
                }
                let warning = match capture {
                    SnapshotCapture::Recorded(pending) => {
                        let manager = manager.expect("captured with a manager");
                        let result = if self.existing.is_some() {
                            manager.finalise_snapshot(pending, &self.after)
                        } else {
                            manager.finalise_created_snapshot(pending, &file, &self.after)
                        };
                        result
                            .err()
                            .map(|error| format!("file written; checkpoint incomplete: {error}"))
                    }
                    SnapshotCapture::Unrecorded(locked) => Some(format!(
                        "file written without a checkpoint: {}",
                        locked.warning
                    )),
                    SnapshotCapture::Skipped => None,
                };
                Ok(warning)
            }
            Err(error) => {
                if let SnapshotCapture::Recorded(pending) = capture {
                    let manager = manager.expect("captured with a manager");
                    let cleanup = if collision {
                        manager.cancel_create_collision(pending)
                    } else if !started {
                        manager.cancel_snapshot(pending)
                    } else {
                        return Err(error.with_note("checkpoint remains incomplete"));
                    };
                    if let Err(cleanup) = cleanup {
                        return Err(error.with_note(format!("checkpoint cancellation: {cleanup}")));
                    }
                }
                Err(error)
            }
        }
    }
}

fn file_error(error: std::io::Error) -> ToolError {
    ToolError::Execution(format!("file change: {error}"))
}
