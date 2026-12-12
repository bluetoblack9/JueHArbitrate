use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::sync::Arc;

use super::target::{ObservedFile, PublishError, TargetPath, VerifiedTarget};
use super::{
    BINARY_SNIFF_BYTES, CheckpointError, CheckpointEvent, CheckpointEventKind, CheckpointManager,
    FileEvent, FileEventKind, PendingSnapshot, SCHEMA_VERSION, encode_row, is_link, write_index,
};
use crate::fs_atomic::{prepare_workspace_file, remove_dir_all_force};

/// Live tool handles plus the optional text shown during edit approval.
pub struct SnapshotBinding {
    pub parent: File,
    pub existing: Option<File>,
    pub preview: Option<Vec<u8>>,
}

pub enum SnapshotCapture {
    Skipped,
    Recorded(PendingSnapshot),
    Unrecorded(UnrecordedSnapshot),
}

/// Holds the project lock when a record could safely be skipped after a storage error.
pub struct UnrecordedSnapshot {
    pub warning: CheckpointError,
    _lock: File,
}

impl CheckpointManager {
    pub fn snapshot_file(
        &self,
        path: &Path,
        tool: &str,
        call_id: &str,
    ) -> Result<Option<PendingSnapshot>, CheckpointError> {
        self.checkpoint_dir()?;
        match self.classify_target(path)? {
            TargetPath::Metadata => return Ok(None),
            TargetPath::Outside => {
                self.warn(&format!(
                    "skipping checkpoint outside the project: {}",
                    path.display()
                ));
                return Ok(None);
            }
            TargetPath::Workspace(_) => {}
        }

        let lock = self.project_lock()?;
        let target = self.verify_target(path)?;
        self.recover_file()?;
        let history = self.load_file_events()?;
        self.ensure_no_pending_target(&history, &target)?;

        let before = target.read()?;
        let seq = self.record_snapshot(&target, &before, history, tool, call_id)?;
        Ok(Some(self.pending(lock, target, before, seq)))
    }

    /// Captures a target under the project lock after the caller revalidates authorization.
    pub fn capture_for_write(
        &self,
        path: &Path,
        tool: &str,
        call_id: &str,
        allow: impl Fn() -> bool,
        prepare: impl FnOnce() -> Result<SnapshotBinding, CheckpointError>,
    ) -> Result<SnapshotCapture, CheckpointError> {
        match self.classify_target(path)? {
            TargetPath::Workspace(_) => {}
            TargetPath::Metadata | TargetPath::Outside => return Ok(SnapshotCapture::Skipped),
        }
        let lock = self.project_lock()?;
        if !allow() {
            return Err(CheckpointError::AuthorizationChanged);
        }
        let binding = prepare()?;
        let target = self.verify_target(path)?;
        target.verify_binding(&binding.parent, binding.existing.as_ref())?;
        if !allow() {
            return Err(CheckpointError::AuthorizationChanged);
        }
        self.recover_file()?;
        let history = self.load_file_events()?;
        self.ensure_no_pending_target(&history, &target)?;
        let before = target.read_with_limit(binding.preview.as_ref().map(Vec::len))?;
        if let Some(preview) = &binding.preview
            && before.bytes.as_ref() != Some(preview)
        {
            return Err(CheckpointError::ExternalModification {
                path: path.into(),
                op: "checkpoint capture after edit preview",
            });
        }
        if !allow() {
            return Err(CheckpointError::AuthorizationChanged);
        }
        match self.record_snapshot(&target, &before, history, tool, call_id) {
            Ok(seq) => Ok(SnapshotCapture::Recorded(
                self.pending(lock, target, before, seq),
            )),
            Err(warning @ CheckpointError::Io(_)) => {
                target.revalidate()?;
                let history = self.load_file_events()?;
                self.ensure_no_pending_target(&history, &target)?;
                Ok(SnapshotCapture::Unrecorded(UnrecordedSnapshot {
                    warning,
                    _lock: lock,
                }))
            }
            Err(error) => Err(error),
        }
    }

    fn record_snapshot(
        &self,
        target: &VerifiedTarget,
        before: &ObservedFile,
        mut history: Vec<FileEvent>,
        tool: &str,
        call_id: &str,
    ) -> Result<u64, CheckpointError> {
        let seq = history
            .last()
            .map_or(0, |event| event.seq)
            .checked_add(1)
            .ok_or_else(|| io::Error::other("file checkpoint sequence exhausted"))?;
        let before_binary = before.bytes.as_deref().is_some_and(is_binary);
        let mut event = FileEvent {
            schema_version: SCHEMA_VERSION,
            seq,
            path: target.key.clone(),
            before_sha: before.sha(),
            after_sha: "0".repeat(64),
            binary: before_binary,
            created_at: self.now(),
            kind: if before.bytes.is_some() {
                FileEventKind::Edit
            } else {
                FileEventKind::Create
            },
            undo_of: None,
            tool: tool.to_owned(),
            tool_call_id: call_id.to_owned(),
            cancelled: false,
            before_mode: before.mode,
            after_mode: if cfg!(unix) { Some(0o7777) } else { None },
        };
        let index = self.file_index_path()?;
        encode_row(&index, history.len() + 1, &event)?;
        event.after_sha.clear();
        event.after_mode = None;

        if let Some(bytes) = &before.bytes
            && !before_binary
        {
            self.put_blob(&event.before_sha, bytes)?;
        }

        target.revalidate()?;
        history.push(event);
        write_index(&index, &history)?;
        Ok(seq)
    }

    fn pending(
        &self,
        lock: File,
        target: VerifiedTarget,
        before: ObservedFile,
        seq: u64,
    ) -> PendingSnapshot {
        PendingSnapshot {
            manager: Arc::clone(&self.identity),
            target,
            before,
            seq,
            write_started: false,
            _lock: lock,
        }
    }

    /// Publishes a replacement tied to this capture. The file identity survives the rename,
    /// so finalisation can distinguish this write from an external replacement with equal bytes.
    pub fn write_snapshot_atomic(
        &self,
        snapshot: &mut PendingSnapshot,
        after_bytes: &[u8],
    ) -> Result<(), CheckpointError> {
        self.check_snapshot_owner(snapshot)?;
        if snapshot.write_started {
            return Err(CheckpointError::InvalidSnapshot);
        }
        if snapshot.target.read()? != snapshot.before {
            return Err(modified(snapshot, "snapshot write"));
        }
        let prepared =
            prepare_workspace_file(&snapshot.target.path, after_bytes, snapshot.before.mode)?;
        if snapshot.target.read()? != snapshot.before {
            return Err(modified(snapshot, "snapshot write"));
        }
        snapshot.write_started = true;
        snapshot
            .target
            .publish_replacement(prepared)
            .map_err(PublishError::into_error)
    }

    pub fn finalise_snapshot(
        &self,
        snapshot: PendingSnapshot,
        after_bytes: &[u8],
    ) -> Result<(), CheckpointError> {
        self.check_snapshot_owner(&snapshot)?;
        let after = snapshot.target.read_with_limit(Some(after_bytes.len()))?;
        if after.bytes.as_deref() != Some(after_bytes) {
            return Err(modified(&snapshot, "snapshot finalisation"));
        }

        let mut history = self.load_file_events()?;
        let event = snapshot.latest_event(&mut history)?;
        let after_binary = is_binary(after_bytes);
        event.after_sha = after.sha();
        event.after_mode = after.mode;
        event.binary |= after_binary;
        let index = self.file_index_path()?;
        if !after_binary {
            self.put_blob(&event.after_sha, after_bytes)?;
        }
        if snapshot.target.read_with_limit(Some(after_bytes.len()))? != after {
            return Err(modified(&snapshot, "snapshot finalisation"));
        }
        write_index(&index, &history)?;
        let notification = CheckpointEvent {
            kind: CheckpointEventKind::File,
            turn: 0,
            path: Some(snapshot.target.path.clone()),
            seq: snapshot.seq,
            label: String::new(),
        };
        drop(snapshot);
        self.emit(&notification);
        Ok(())
    }

    /// Finalises an exclusive creation using the identity of the live creation handle.
    pub fn finalise_created_snapshot(
        &self,
        mut snapshot: PendingSnapshot,
        created: &File,
        after_bytes: &[u8],
    ) -> Result<(), CheckpointError> {
        self.check_snapshot_owner(&snapshot)?;
        if snapshot.write_started || snapshot.before.bytes.is_some() {
            return Err(CheckpointError::InvalidSnapshot);
        }
        snapshot.target.bind_created(created)?;
        snapshot.write_started = true;
        self.finalise_snapshot(snapshot, after_bytes)
    }

    /// Cancels a create capture after the caller's exclusive creation reported a collision.
    pub fn cancel_create_collision(
        &self,
        snapshot: PendingSnapshot,
    ) -> Result<(), CheckpointError> {
        self.check_snapshot_owner(&snapshot)?;
        if snapshot.write_started || snapshot.before.bytes.is_some() {
            return Err(CheckpointError::InvalidSnapshot);
        }
        snapshot.target.revalidate_parents()?;
        let mut history = self.load_file_events()?;
        snapshot.latest_event(&mut history)?.cancelled = true;
        snapshot.target.revalidate_parents()?;
        write_index(&self.file_index_path()?, &history)
    }

    pub fn cancel_snapshot(&self, snapshot: PendingSnapshot) -> Result<(), CheckpointError> {
        self.check_snapshot_owner(&snapshot)?;
        if snapshot.write_started || snapshot.target.read()? != snapshot.before {
            return Err(modified(&snapshot, "snapshot cancellation"));
        }
        let mut history = self.load_file_events()?;
        snapshot.latest_event(&mut history)?.cancelled = true;
        if snapshot.target.read()? != snapshot.before {
            return Err(modified(&snapshot, "snapshot cancellation"));
        }
        write_index(&self.file_index_path()?, &history)
    }

    fn check_snapshot_owner(&self, snapshot: &PendingSnapshot) -> Result<(), CheckpointError> {
        self.checkpoint_dir()?;
        if !Arc::ptr_eq(&self.identity, &snapshot.manager) {
            return Err(CheckpointError::InvalidSnapshot);
        }
        Ok(())
    }

    pub fn on_session_end(&self) {
        if let Err(err) = self.cleanup_file_checkpoints() {
            self.warn(&format!("checkpoint session cleanup: {err}"));
        }
    }

    fn cleanup_file_checkpoints(&self) -> Result<(), CheckpointError> {
        let dir = self.file_checkpoint_dir()?;
        let _lock = self.project_lock()?;
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() && !is_link(&meta) => {}
            Ok(_) => return Err(CheckpointError::InvalidTarget(dir)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        }
        self.recover_file()?;
        if !self.cfg.keep_on_exit {
            remove_dir_all_force(&dir)?;
        }
        Ok(())
    }
}

impl PendingSnapshot {
    fn latest_event<'a>(
        &self,
        history: &'a mut [FileEvent],
    ) -> Result<&'a mut FileEvent, CheckpointError> {
        history
            .last_mut()
            .filter(|event| {
                event.seq == self.seq
                    && event.path == self.target.key
                    && matches!(event.kind, FileEventKind::Create | FileEventKind::Edit)
                    && event.before_sha == self.before.sha()
                    && event.before_mode == self.before.mode
                    && event.after_sha.is_empty()
                    && !event.cancelled
            })
            .ok_or(CheckpointError::InvalidSnapshot)
    }
}

fn modified(snapshot: &PendingSnapshot, op: &'static str) -> CheckpointError {
    CheckpointError::ExternalModification {
        path: snapshot.target.path.clone(),
        op,
    }
}

fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_SNIFF_BYTES).any(|byte| *byte == 0)
}
