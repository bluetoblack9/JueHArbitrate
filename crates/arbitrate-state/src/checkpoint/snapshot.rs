use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;

use super::target::{PublishError, TargetPath};
use super::{
    BINARY_SNIFF_BYTES, CheckpointError, CheckpointEvent, CheckpointEventKind, CheckpointManager,
    FileEvent, FileEventKind, PendingSnapshot, SCHEMA_VERSION, encode_row, is_link, write_index,
};
use crate::fs_atomic::{prepare_workspace_file, remove_dir_all_force};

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
        let mut history = self.load_file_events()?;
        self.ensure_no_pending_target(&history, &target)?;

        let before = target.read()?;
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
        Ok(Some(PendingSnapshot {
            manager: Arc::clone(&self.identity),
            target,
            before,
            seq,
            write_started: false,
            _lock: lock,
        }))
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
        let after = snapshot.target.read()?;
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
        if snapshot.target.read()? != after {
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
