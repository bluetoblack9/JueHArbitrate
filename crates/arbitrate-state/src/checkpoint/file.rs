use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs_atomic::{atomic_write_bytes, prepare_workspace_file, sha256_hex};

use super::target::{ObservedFile, PublishError, VerifiedTarget};
use super::{
    CheckpointError, CheckpointManager, FileEvent, FileEventKind, Object, RedoOptions, RedoOutcome,
    RedoResult, SCHEMA_VERSION, UndoOptions, UndoOutcome, UndoResult, ZERO_SHA, corrupt_json,
    deserialize_object, encode_row, is_link, read_index, reject_pending, required_nullable,
    write_index,
};

const DEFAULT_WORKSPACE_MODE: u32 = 0o644;
const UNIX_PERMISSIONS: u32 = 0o7777;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreFileState {
    exists: bool,
    #[serde(deserialize_with = "required_nullable")]
    sha256: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    mode: Option<u32>,
}

impl RestoreFileState {
    fn observed(file: &ObservedFile) -> Self {
        Self {
            exists: file.bytes.is_some(),
            sha256: file.bytes.as_deref().map(sha256_hex),
            mode: file.mode,
        }
    }

    fn valid(&self) -> bool {
        if self.exists {
            self.sha256.as_deref().is_some_and(is_sha256)
                && valid_mode(self.mode)
                && (self.mode.is_some() == cfg!(unix))
        } else {
            self.sha256.is_none() && self.mode.is_none()
        }
    }

    fn sha(&self) -> &str {
        self.sha256.as_deref().unwrap_or(ZERO_SHA)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileRestoreIntent {
    schema_version: u32,
    target_seq: u64,
    #[serde(deserialize_with = "deserialize_object")]
    audit_event: FileEvent,
    #[serde(deserialize_with = "deserialize_object")]
    before_state: RestoreFileState,
    #[serde(deserialize_with = "deserialize_object")]
    after_state: RestoreFileState,
}

#[derive(Clone, Copy)]
enum Direction {
    Undo,
    Redo,
}

impl Direction {
    fn from_audit(kind: FileEventKind) -> Option<Self> {
        match kind {
            FileEventKind::Undo => Some(Self::Undo),
            FileEventKind::Redo => Some(Self::Redo),
            FileEventKind::Create | FileEventKind::Edit => None,
        }
    }

    fn kind(self) -> FileEventKind {
        match self {
            Self::Undo => FileEventKind::Undo,
            Self::Redo => FileEventKind::Redo,
        }
    }

    fn op(self) -> &'static str {
        match self {
            Self::Undo => "undo",
            Self::Redo => "redo",
        }
    }

    fn expected_sha(self, origin: &FileEvent) -> &str {
        match self {
            Self::Undo => &origin.after_sha,
            Self::Redo => &origin.before_sha,
        }
    }

    fn destination(self, origin: &FileEvent) -> (&str, Option<u32>) {
        match self {
            Self::Undo => (&origin.before_sha, origin.before_mode),
            Self::Redo => (&origin.after_sha, origin.after_mode),
        }
    }

    fn no_candidate(self, path: Option<PathBuf>) -> CheckpointError {
        match self {
            Self::Undo => CheckpointError::NoUndoable(path),
            Self::Redo => CheckpointError::NoRedoable(path),
        }
    }
}

#[derive(Default)]
struct PathReplay {
    applied: BTreeSet<u64>,
    undone: BTreeSet<u64>,
    blocked: bool,
}

impl PathReplay {
    fn candidate(&self, direction: Direction) -> Option<u64> {
        match direction {
            Direction::Undo => self.applied.last().copied(),
            Direction::Redo => self.undone.first().copied(),
        }
    }
}

#[derive(Default)]
struct Replay<'a> {
    paths: HashMap<&'a str, PathReplay>,
    origins: HashMap<u64, &'a FileEvent>,
}

impl<'a> Replay<'a> {
    fn read(path: &Path, rows: &'a [FileEvent]) -> Result<Self, CheckpointError> {
        let mut replay = Self::default();
        for (offset, row) in rows.iter().enumerate() {
            if let Some(direction) = Direction::from_audit(row.kind) {
                replay
                    .apply_audit(row, direction)
                    .map_err(|detail| corrupt_json(path, offset + 1, detail))?;
            } else {
                replay.register(row);
            }
        }
        Ok(replay)
    }

    fn register(&mut self, row: &'a FileEvent) {
        if row.cancelled {
            return;
        }
        let path = self.paths.entry(&row.path).or_default();
        if pending_capture(row) {
            path.blocked = true;
        } else {
            // A new capture discards the redo branch while retaining its rows in the index.
            path.undone.clear();
        }
        path.applied.insert(row.seq);
        self.origins.insert(row.seq, row);
    }

    fn transition_target(&self, audit: &FileEvent, direction: Direction) -> Option<&'a FileEvent> {
        let origin = self.origins.get(&audit.undo_of?)?;
        let path = self.paths.get(audit.path.as_str())?;
        if origin.path == audit.path
            && origin.seq < audit.seq
            && !origin.binary
            && !path.blocked
            && path.candidate(direction) == Some(origin.seq)
        {
            Some(origin)
        } else {
            None
        }
    }

    fn apply_audit(&mut self, row: &FileEvent, direction: Direction) -> Result<(), &'static str> {
        let origin = self
            .transition_target(row, direction)
            .ok_or("invalid file audit transition")?;
        let path = self
            .paths
            .get_mut(origin.path.as_str())
            .ok_or("missing file checkpoint path")?;
        match direction {
            Direction::Undo => {
                path.applied.remove(&origin.seq);
                path.undone.insert(origin.seq);
            }
            Direction::Redo => {
                path.undone.remove(&origin.seq);
                path.applied.insert(origin.seq);
            }
        }
        Ok(())
    }

    fn candidate(&self, path_key: Option<&str>, direction: Direction) -> Option<&'a FileEvent> {
        let seq = match path_key {
            Some(key) => self.paths.get(key)?.candidate(direction),
            None => {
                let candidates = self
                    .paths
                    .values()
                    .filter_map(|path| path.candidate(direction));
                match direction {
                    Direction::Undo => candidates.max(),
                    Direction::Redo => candidates.min(),
                }
            }
        }?;
        self.origins.get(&seq).copied()
    }
}

fn pending_capture(event: &FileEvent) -> bool {
    Direction::from_audit(event.kind).is_none() && !event.cancelled && event.after_sha.is_empty()
}

fn is_sha256(sha: &str) -> bool {
    sha.len() == 64
        && sha
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn is_file_sha(sha: &str) -> bool {
    sha == ZERO_SHA || is_sha256(sha)
}

fn valid_mode(mode: Option<u32>) -> bool {
    mode.is_none_or(|mode| cfg!(unix) && mode <= UNIX_PERMISSIONS)
}

fn valid_event_fields(event: &FileEvent) -> bool {
    let audit = Direction::from_audit(event.kind).is_some();
    is_file_sha(&event.before_sha)
        && (is_file_sha(&event.after_sha) || (!audit && event.after_sha.is_empty()))
        && valid_mode(event.before_mode)
        && valid_mode(event.after_mode)
        && (event.before_sha != ZERO_SHA || event.before_mode.is_none())
        && (!matches!(event.after_sha.as_str(), "" | ZERO_SHA) || event.after_mode.is_none())
        && (audit == event.undo_of.is_some())
        && (!audit || (!event.cancelled && !event.binary))
        && (!event.cancelled || event.after_sha.is_empty())
}

fn next_seq(rows: &[FileEvent]) -> Option<u64> {
    rows.last().map_or(0, |row| row.seq).checked_add(1)
}

fn matches_destination_mode(
    before: &RestoreFileState,
    after: &RestoreFileState,
    historical: Option<u32>,
) -> bool {
    if !after.exists || !cfg!(unix) {
        return true;
    }
    if before.exists {
        return after.mode == before.mode;
    }
    if let Some(mode) = historical {
        return after.mode == Some(mode);
    }
    after
        .mode
        .is_some_and(|mode| mode & !DEFAULT_WORKSPACE_MODE == 0)
}

impl CheckpointManager {
    pub(super) fn file_index_path(&self) -> Result<PathBuf, CheckpointError> {
        Ok(self.file_checkpoint_dir()?.join("index.jsonl"))
    }

    fn file_intent_path(&self) -> Result<PathBuf, CheckpointError> {
        Ok(self.file_checkpoint_dir()?.join("restore-pending.json"))
    }

    pub(super) fn load_file_events(&self) -> Result<Vec<FileEvent>, CheckpointError> {
        let path = self.file_index_path()?;
        let rows: Vec<FileEvent> = read_index(&path)?;
        let mut prev = 0;
        for (offset, event) in rows.iter().enumerate() {
            if event.seq <= prev || !valid_event_fields(event) {
                return Err(corrupt_json(
                    &path,
                    offset + 1,
                    "invalid file checkpoint row",
                ));
            }
            self.indexed_target_path(&event.path)?;
            prev = event.seq;
        }
        Replay::read(&path, &rows)?;
        Ok(rows)
    }

    pub(super) fn ensure_no_pending_target(
        &self,
        rows: &[FileEvent],
        target: &VerifiedTarget,
    ) -> Result<(), CheckpointError> {
        self.ensure_no_pending_key(rows, &target.key)
    }

    fn ensure_no_pending_key(&self, rows: &[FileEvent], key: &str) -> Result<(), CheckpointError> {
        for event in rows.iter().filter(|event| pending_capture(event)) {
            if event.path == key
                || self
                    .verify_target(Path::new(&event.path))
                    .is_ok_and(|legacy| legacy.key == key)
            {
                return Err(CheckpointError::MissingAfterSha(PathBuf::from(key)));
            }
        }
        Ok(())
    }

    fn blob_path(&self, sha: &str) -> PathBuf {
        // Callers validate the digest before mapping it into three components.
        Path::new("blobs/sha256")
            .join(&sha[..2])
            .join(&sha[2..4])
            .join(&sha[4..])
    }

    pub(super) fn put_blob(&self, sha: &str, bytes: &[u8]) -> Result<(), CheckpointError> {
        let dir = self.file_checkpoint_dir()?;
        if !is_sha256(sha) || sha256_hex(bytes) != sha {
            return Err(CheckpointError::MissingBlob {
                sha: sha.to_owned(),
                path: dir,
            });
        }
        let path = dir.join(self.blob_path(sha));
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta.is_file() || is_link(&meta) || fs::read(&path)? != bytes {
                    return Err(CheckpointError::MissingBlob {
                        sha: sha.to_owned(),
                        path,
                    });
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                atomic_write_bytes(&path, bytes, true)?;
            }
            Err(err) => return Err(err.into()),
        }
        Ok(())
    }

    fn read_blob(&self, sha: &str) -> Result<Vec<u8>, CheckpointError> {
        let path = self.file_checkpoint_dir()?.join(self.blob_path(sha));
        let invalid = || CheckpointError::MissingBlob {
            sha: sha.to_owned(),
            path: path.clone(),
        };
        let map_error = |err: io::Error| {
            if err.kind() == io::ErrorKind::NotFound {
                invalid()
            } else {
                err.into()
            }
        };
        let meta = fs::symlink_metadata(&path).map_err(map_error)?;
        if !meta.is_file() || is_link(&meta) {
            return Err(invalid());
        }
        let bytes = fs::read(&path).map_err(map_error)?;
        if sha256_hex(&bytes) != sha {
            return Err(invalid());
        }
        Ok(bytes)
    }

    pub fn file_events(&self) -> Result<Vec<FileEvent>, CheckpointError> {
        self.with_read_lock(|| {
            reject_pending(&self.file_intent_path()?)?;
            self.load_file_events()
        })
    }

    pub(super) fn recover_file(&self) -> Result<(), CheckpointError> {
        let pending = self.file_intent_path()?;
        let conflict = || CheckpointError::RecoveryRequired(pending.clone());
        match fs::symlink_metadata(&pending) {
            Ok(meta) if meta.is_file() && !is_link(&meta) => {}
            Ok(_) => return Err(conflict()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        }
        let Object(intent): Object<FileRestoreIntent> =
            serde_json::from_slice(&fs::read(&pending)?).map_err(|_| conflict())?;

        let index = self.file_index_path()?;
        let mut rows = self.load_file_events()?;
        let audit = &intent.audit_event;
        let Some(direction) = Direction::from_audit(audit.kind) else {
            return Err(conflict());
        };
        let published = rows.last() == Some(audit);
        let prefix = &rows[..rows.len() - usize::from(published)];
        if intent.schema_version != SCHEMA_VERSION
            || audit.schema_version != SCHEMA_VERSION
            || audit.undo_of != Some(intent.target_seq)
            || !valid_event_fields(audit)
            || Some(audit.seq) != next_seq(prefix)
            || !intent.before_state.valid()
            || !intent.after_state.valid()
            || audit.before_sha != intent.before_state.sha()
            || audit.after_sha != intent.after_state.sha()
            || audit.before_mode != intent.before_state.mode
            || audit.after_mode != intent.after_state.mode
        {
            return Err(conflict());
        }
        let replay = Replay::read(&index, prefix)?;
        let origin = replay
            .transition_target(audit, direction)
            .ok_or_else(conflict)?;
        let (destination_sha, destination_mode) = direction.destination(origin);
        if audit.after_sha != destination_sha
            || !matches_destination_mode(
                &intent.before_state,
                &intent.after_state,
                destination_mode,
            )
            || encode_row(&index, prefix.len() + 1, audit).is_err()
        {
            return Err(conflict());
        }

        let target = self
            .verify_target(Path::new(&audit.path))
            .map_err(|_| conflict())?;
        if target.key != audit.path {
            return Err(conflict());
        }
        let actual = RestoreFileState::observed(&target.read().map_err(|_| conflict())?);
        if actual == intent.after_state {
            if !published {
                rows.push(intent.audit_event);
                write_index(&index, &rows)?;
            }
        } else if published || actual != intent.before_state {
            return Err(conflict());
        }
        fs::remove_file(&pending)?;
        Ok(())
    }

    pub fn undo(&self, opts: UndoOptions) -> UndoOutcome {
        let mut completed = Vec::new();
        let error = self
            .restore_files(
                opts.path.as_deref(),
                opts.count,
                opts.force,
                Direction::Undo,
                |event, path| {
                    let restored = if event.before_sha == ZERO_SHA {
                        format!("removed {} (file did not exist before)", path.display())
                    } else {
                        format!("restored {} to its prior state", path.display())
                    };
                    completed.push(UndoResult {
                        before_sha: event.before_sha.clone(),
                        event,
                        path,
                        restored,
                    });
                },
            )
            .err();
        UndoOutcome { completed, error }
    }

    pub fn redo(&self, opts: RedoOptions) -> RedoOutcome {
        let mut completed = Vec::new();
        let error = self
            .restore_files(
                opts.path.as_deref(),
                opts.count,
                opts.force,
                Direction::Redo,
                |event, path| {
                    let restored = if event.after_sha == ZERO_SHA {
                        format!("removed {} again", path.display())
                    } else {
                        format!("restored {} to its later state", path.display())
                    };
                    completed.push(RedoResult {
                        event,
                        path,
                        restored,
                    });
                },
            )
            .err();
        RedoOutcome { completed, error }
    }

    fn restore_files(
        &self,
        requested: Option<&Path>,
        count: usize,
        force: bool,
        direction: Direction,
        mut complete: impl FnMut(FileEvent, PathBuf),
    ) -> Result<(), CheckpointError> {
        let _lock = self.project_lock()?;
        let requested = requested
            .map(|path| {
                let target = self.verify_target(path)?;
                Ok::<_, CheckpointError>((target.path, target.key))
            })
            .transpose()?;
        self.recover_file()?;
        let index = self.file_index_path()?;
        let pending = self.file_intent_path()?;
        let mut rows = self.load_file_events()?;
        for _ in 0..count.max(1) {
            if let Some((_, key)) = requested.as_ref() {
                self.ensure_no_pending_key(&rows, key)?;
            }
            let key = requested.as_ref().map(|(_, key)| key.as_str());
            let replay = Replay::read(&index, &rows)?;
            let origin = replay.candidate(key, direction).cloned().ok_or_else(|| {
                direction.no_candidate(requested.as_ref().map(|(path, _)| path.clone()))
            })?;
            let mut target = self.verify_target(Path::new(&origin.path))?;
            if target.key != origin.path {
                return Err(CheckpointError::InvalidTarget(target.path));
            }
            self.ensure_no_pending_target(&rows, &target)?;
            if origin.binary {
                return Err(CheckpointError::BinaryFile(target.path));
            }

            let before_state = RestoreFileState::observed(&target.read()?);
            let target_path = target.path.clone();
            let external_change = || CheckpointError::ExternalModification {
                path: target_path.clone(),
                op: direction.op(),
            };
            if !force && before_state.sha() != direction.expected_sha(&origin) {
                return Err(external_change());
            }

            let (destination_sha, destination_mode) = direction.destination(&origin);
            let (prepared, after_state) = if destination_sha == ZERO_SHA {
                (
                    None,
                    RestoreFileState {
                        exists: false,
                        sha256: None,
                        mode: None,
                    },
                )
            } else {
                let bytes = self.read_blob(destination_sha)?;
                let mode = if before_state.exists {
                    before_state.mode
                } else {
                    destination_mode
                };
                target.revalidate()?;
                let prepared = prepare_workspace_file(&target.path, &bytes, mode)?;
                let actual_mode = prepared.mode();
                (
                    Some(prepared),
                    RestoreFileState {
                        exists: true,
                        sha256: Some(destination_sha.to_owned()),
                        mode: actual_mode,
                    },
                )
            };

            if !matches_destination_mode(&before_state, &after_state, destination_mode) {
                return Err(
                    io::Error::other("could not preserve checkpoint file permissions").into(),
                );
            }
            let seq = next_seq(&rows)
                .ok_or_else(|| corrupt_json(&index, rows.len(), "file sequence exhausted"))?;
            let audit_event = FileEvent {
                schema_version: SCHEMA_VERSION,
                seq,
                path: target.key.clone(),
                before_sha: before_state.sha().to_owned(),
                after_sha: after_state.sha().to_owned(),
                binary: false,
                created_at: self.now(),
                kind: direction.kind(),
                undo_of: Some(origin.seq),
                tool: String::new(),
                tool_call_id: String::new(),
                cancelled: false,
                before_mode: before_state.mode,
                after_mode: after_state.mode,
            };
            let intent = FileRestoreIntent {
                schema_version: SCHEMA_VERSION,
                target_seq: origin.seq,
                audit_event,
                before_state,
                after_state,
            };
            encode_row(&index, rows.len() + 1, &intent.audit_event)?;
            let bytes =
                serde_json::to_vec(&intent).map_err(|err| corrupt_json(&pending, 1, err))?;
            // Check that the caller's file is still the verified source immediately
            // before recording an intent. A failure here is pre-publication and
            // must not be mistaken for an interrupted restore on the next process.
            if RestoreFileState::observed(&target.read()?) != intent.before_state {
                return Err(external_change());
            }
            atomic_write_bytes(&pending, &bytes, true)?;

            let immediate_before = match target.read() {
                Ok(actual) => RestoreFileState::observed(&actual),
                Err(error) => {
                    fs::remove_file(&pending)?;
                    return Err(error);
                }
            };
            if immediate_before != intent.before_state {
                fs::remove_file(&pending)?;
                return Err(external_change());
            }
            if let Some(prepared) = prepared {
                match target.publish_replacement(prepared) {
                    Ok(()) => {}
                    Err(PublishError::NotPublished(error)) => {
                        fs::remove_file(&pending)?;
                        return Err(error);
                    }
                    Err(PublishError::Ambiguous(error)) => return Err(error),
                }
            } else if intent.before_state.exists {
                if let Err(error) = target.revalidate() {
                    fs::remove_file(&pending)?;
                    return Err(error);
                }
                target.release_file();
                fs::remove_file(&target.path)?;
                if self.verify_target(&target.path)?.read()?.bytes.is_some() {
                    return Err(external_change());
                }
            }
            rows.push(intent.audit_event);
            write_index(&index, &rows)?;
            complete(origin, target.path);
            fs::remove_file(&pending)?;
        }
        Ok(())
    }
}
