//! Checkpoint domain types decoupled from upper permission policies.

use serde::{Deserialize, Serialize};

/// State-layer classification of a destructive action that may trigger a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Write,
    Edit,
    MutatingBash,
}

/// Summary passed by upper layers when requesting a turn-level git checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionSummary {
    pub kind: ChangeKind,
    pub label: String,
}
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use arbitrate_core::paths::{Paths, normalize_canonical_path};
use serde::de::{self, DeserializeOwned, MapAccess, Visitor, value::MapAccessDeserializer};

use crate::fs_atomic::{
    BoundedReadError, atomic_write_bytes, ensure_private_dir, read_lines_bounded, unix_now_secs,
};
use crate::session::validate_id;

mod file;
mod git;
mod snapshot;
mod target;

pub use snapshot::{SnapshotBinding, SnapshotCapture, UnrecordedSnapshot};

// 保留 M2.0 既有导出：ChangeKind, ActionSummary
pub const SCHEMA_VERSION: u32 = 1;
pub const ZERO_SHA: &str = "0";
pub const GIT_REF_PREFIX: &str = "refs/arbitrate/checkpoints";
pub const BINARY_SNIFF_BYTES: usize = 1024;
pub const LABEL_MAX_CHARS: usize = 60;
pub const MAX_JSONL_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

pub trait GitRunner: Send + Sync {
    fn run(&self, cwd: &Path, args: &[&str]) -> io::Result<GitOutput>;
}
pub struct SystemGitRunner;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointEventKind {
    Git,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointEvent {
    pub kind: CheckpointEventKind,
    pub turn: u64,
    pub path: Option<PathBuf>,
    pub seq: u64,
    pub label: String,
}

pub trait CheckpointSink: Send + Sync {
    fn warn(&self, msg: &str);
    fn on_checkpoint(&self, _event: &CheckpointEvent) {}
}
pub struct NoopSink;

pub struct CheckpointConfig {
    pub root: PathBuf,
    pub session_id: String,
    pub project_abs: PathBuf,
    pub cwd: PathBuf,
    pub keep_on_exit: bool,
    pub sink: Option<Arc<dyn CheckpointSink>>,
    pub git: Option<Arc<dyn GitRunner>>,
    pub clock: Option<Arc<dyn Fn() -> i64 + Send + Sync>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCheckpoint {
    pub schema_version: u32,
    pub turn: u64,
    pub ref_name: String,
    pub commit_sha: String,
    pub kind: ChangeKind,
    #[serde(default)]
    pub label: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub head_before: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RestoreOptions {
    pub turn: u64,
    pub dry_run: bool,
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreResult {
    pub checkpoint: GitCheckpoint,
    pub affected_files: Vec<String>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileEventKind {
    Create,
    Edit,
    Undo,
    Redo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEvent {
    pub schema_version: u32,
    pub seq: u64,
    pub path: String,
    pub before_sha: String,
    pub after_sha: String,
    #[serde(default)]
    pub binary: bool,
    pub created_at: i64,
    #[serde(default = "default_edit_kind")]
    pub kind: FileEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_of: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool_call_id: String,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_mode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_mode: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UndoOptions {
    pub path: Option<PathBuf>,
    pub count: usize,
    pub force: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoResult {
    pub event: FileEvent,
    pub path: PathBuf,
    pub before_sha: String,
    pub restored: String,
}
#[derive(Debug)]
pub struct UndoOutcome {
    pub completed: Vec<UndoResult>,
    pub error: Option<CheckpointError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RedoOptions {
    pub path: Option<PathBuf>,
    pub count: usize,
    pub force: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedoResult {
    pub event: FileEvent,
    pub path: PathBuf,
    pub restored: String,
}
#[derive(Debug)]
pub struct RedoOutcome {
    pub completed: Vec<RedoResult>,
    pub error: Option<CheckpointError>,
}

#[derive(Debug)]
pub enum CheckpointError {
    NotConfigured,
    InvalidSessionId(String),
    InvalidTarget(PathBuf),
    InvalidSnapshot,
    AuthorizationChanged,
    RecoveryRequired(PathBuf),
    NoGitCheckpoints,
    TurnNotFound(u64),
    DirtyWorkingTree(String),
    NoUndoable(Option<PathBuf>),
    NoRedoable(Option<PathBuf>),
    BinaryFile(PathBuf),
    ExternalModification {
        path: PathBuf,
        op: &'static str,
    },
    MissingAfterSha(PathBuf),
    MissingBlob {
        sha: String,
        path: PathBuf,
    },
    InvalidSchemaVersion {
        path: PathBuf,
        line: usize,
        found: u32,
    },
    MissingSchemaVersion {
        path: PathBuf,
        line: usize,
    },
    CorruptJson {
        path: PathBuf,
        line: usize,
        detail: String,
    },
    LineTooLong {
        path: PathBuf,
        line: usize,
        limit: usize,
    },
    GitCommand(String),
    Io(io::Error),
}

pub struct PendingSnapshot {
    manager: Arc<()>,
    target: target::VerifiedTarget,
    before: target::ObservedFile,
    seq: u64,
    write_started: bool,
    _lock: File,
}

pub struct CheckpointManager {
    cfg: CheckpointConfig,
    git_state: Mutex<git::GitState>,
    identity: Arc<()>,
}

impl CheckpointManager {
    pub fn new(mut cfg: CheckpointConfig) -> Self {
        cfg.project_abs = normalize_canonical_path(&cfg.project_abs);
        cfg.cwd = normalize_canonical_path(&cfg.cwd);
        Self {
            cfg,
            git_state: Mutex::new(git::GitState::default()),
            identity: Arc::new(()),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.cfg.session_id
    }

    pub fn project_abs(&self) -> &Path {
        &self.cfg.project_abs
    }

    pub fn checkpoint_dir(&self) -> Result<PathBuf, CheckpointError> {
        validate_id(self.session_id())
            .map_err(|_| CheckpointError::InvalidSessionId(self.session_id().to_owned()))?;
        if self.cfg.root.as_os_str().is_empty() || !self.cfg.project_abs.is_absolute() {
            return Err(CheckpointError::NotConfigured);
        }
        Paths::from_root(&self.cfg.root)
            .session_checkpoint_dir(self.project_abs(), self.session_id())
            .map_err(|_| CheckpointError::NotConfigured)
    }

    pub fn file_checkpoint_dir(&self) -> Result<PathBuf, CheckpointError> {
        Ok(self.checkpoint_dir()?.join("checkpoints"))
    }

    fn lock_path(&self) -> Result<PathBuf, CheckpointError> {
        self.checkpoint_dir()?;
        Ok(Paths::from_root(&self.cfg.root)
            .project_dir(self.project_abs())
            .join(".checkpoint.lock"))
    }

    fn project_lock(&self) -> Result<File, CheckpointError> {
        let path = self.lock_path()?;
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;

            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;

            options.custom_flags(crate::assets::FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options.open(path)?;
        check_lock_file(&file)?;
        file.lock()?;
        Ok(file)
    }

    fn with_read_lock<T>(
        &self,
        read: impl Fn() -> Result<T, CheckpointError>,
    ) -> Result<T, CheckpointError> {
        let path = self.lock_path()?;
        if let Some(lock) = open_read_lock(&path)? {
            lock.lock_shared()?;
            return read();
        }
        let first = read();
        if let Some(lock) = open_read_lock(&path)? {
            lock.lock_shared()?;
            return read();
        }
        first
    }

    fn now(&self) -> i64 {
        self.cfg
            .clock
            .as_ref()
            .map_or_else(unix_now_secs, |clock| clock())
    }

    fn warn(&self, msg: &str) {
        if let Some(sink) = &self.cfg.sink {
            sink.warn(msg);
        }
    }

    fn emit(&self, event: &CheckpointEvent) {
        if let Some(sink) = &self.cfg.sink {
            sink.on_checkpoint(event);
        }
    }
}

fn open_read_lock(path: &Path) -> Result<Option<File>, CheckpointError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        options.custom_flags(crate::assets::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    match options.open(path) {
        Ok(file) => {
            check_lock_file(&file)?;
            Ok(Some(file))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn check_lock_file(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid checkpoint lock",
        ));
    }
    Ok(())
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        meta.file_type().is_symlink()
            || meta.file_attributes() & crate::assets::FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

impl GitRunner for SystemGitRunner {
    fn run(&self, cwd: &Path, args: &[&str]) -> io::Result<GitOutput> {
        let output = Command::new("git").current_dir(cwd).args(args).output()?;
        Ok(GitOutput {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

impl CheckpointSink for NoopSink {
    fn warn(&self, _: &str) {}
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthorizationChanged => f.write_str("checkpoint authorization changed"),
            Self::NotConfigured => write!(f, "checkpoint storage is not configured"),
            Self::InvalidSessionId(id) => write!(f, "invalid checkpoint session ID {id:?}"),
            Self::InvalidTarget(path) => write!(f, "invalid checkpoint target {}", path.display()),
            Self::InvalidSnapshot => {
                write!(f, "snapshot does not belong to this manager and target")
            }
            Self::RecoveryRequired(path) => {
                write!(f, "checkpoint recovery required at {}", path.display())
            }
            Self::NoGitCheckpoints => write!(f, "no Git checkpoints"),
            Self::TurnNotFound(turn) => write!(f, "no checkpoint for turn {turn}"),
            Self::DirtyWorkingTree(status) => write!(f, "Git working tree has changes: {status}"),
            Self::NoUndoable(path) => write!(f, "no undoable checkpoint for {path:?}"),
            Self::NoRedoable(path) => write!(f, "no redoable checkpoint for {path:?}"),
            Self::BinaryFile(path) => write!(f, "cannot restore binary file {}", path.display()),
            Self::ExternalModification { path, op } => {
                write!(f, "{op} conflicts with changes to {}", path.display())
            }
            Self::MissingAfterSha(path) => write!(f, "incomplete snapshot for {}", path.display()),
            Self::MissingBlob { sha, path } => {
                write!(f, "missing or invalid blob {sha} at {}", path.display())
            }
            Self::InvalidSchemaVersion { path, line, found } => write!(
                f,
                "{}:{line} has unsupported schema version {found}",
                path.display()
            ),
            Self::MissingSchemaVersion { path, line } => {
                write!(f, "{}:{line} is missing schema_version", path.display())
            }
            Self::CorruptJson { path, line, detail } => {
                write!(f, "{}:{line}: {detail}", path.display())
            }
            Self::LineTooLong { path, line, limit } => {
                write!(f, "{}:{line} exceeds {limit} bytes", path.display())
            }
            Self::GitCommand(detail) => write!(f, "Git checkpoint command failed: {detail}"),
            Self::Io(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for CheckpointError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for CheckpointError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

fn default_edit_kind() -> FileEventKind {
    FileEventKind::Edit
}

/// Keeps typed JSON decoding in the map visitor, so arrays and duplicate keys stay distinguishable.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        deserialize_object(decoder).map(Self)
    }
}

fn deserialize_object<'de, D, T>(decoder: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct ObjectVisitor<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON object")
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }

    decoder.deserialize_map(ObjectVisitor(std::marker::PhantomData))
}

fn required_nullable<'de, D, T>(decoder: D) -> Result<Option<T>, D::Error>
where
    D: de::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(decoder)
}

fn corrupt_json(path: &Path, line: usize, detail: impl ToString) -> CheckpointError {
    CheckpointError::CorruptJson {
        path: path.to_owned(),
        line,
        detail: detail.to_string(),
    }
}

fn read_index<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>, CheckpointError> {
    let rows = match read_lines_bounded(path, MAX_JSONL_LINE_BYTES) {
        Ok(rows) => rows,
        Err(BoundedReadError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(BoundedReadError::Io(err)) => return Err(err.into()),
        Err(BoundedReadError::LineTooLong { line_no, limit }) => {
            return Err(CheckpointError::LineTooLong {
                path: path.to_owned(),
                line: line_no,
                limit,
            });
        }
        Err(BoundedReadError::InvalidUtf8 { line_no }) => {
            return Err(corrupt_json(path, line_no, "invalid UTF-8"));
        }
    };
    rows.into_iter()
        .enumerate()
        .map(|(offset, row)| {
            #[derive(Deserialize)]
            struct Version {
                #[serde(default, deserialize_with = "deserialize_version")]
                schema_version: Option<u32>,
            }

            fn deserialize_version<'de, D: serde::Deserializer<'de>>(
                decoder: D,
            ) -> Result<Option<u32>, D::Error> {
                u32::deserialize(decoder).map(Some)
            }

            let line = offset + 1;
            let Object(version) = serde_json::from_str::<Object<Version>>(&row)
                .map_err(|err| corrupt_json(path, line, err))?;
            match version.schema_version {
                Some(SCHEMA_VERSION) => {}
                Some(found) => {
                    return Err(CheckpointError::InvalidSchemaVersion {
                        path: path.to_owned(),
                        line,
                        found,
                    });
                }
                None => {
                    return Err(CheckpointError::MissingSchemaVersion {
                        path: path.to_owned(),
                        line,
                    });
                }
            }
            serde_json::from_str::<Object<T>>(&row)
                .map(|row| row.0)
                .map_err(|err| corrupt_json(path, line, err))
        })
        .collect()
}

fn encode_row<T: Serialize>(path: &Path, line: usize, row: &T) -> Result<Vec<u8>, CheckpointError> {
    let mut bytes = serde_json::to_vec(row).map_err(|err| corrupt_json(path, line, err))?;
    if bytes.len() > MAX_JSONL_LINE_BYTES {
        return Err(CheckpointError::LineTooLong {
            path: path.to_owned(),
            line,
            limit: MAX_JSONL_LINE_BYTES,
        });
    }
    bytes.push(b'\n');
    Ok(bytes)
}

fn write_index<T: Serialize>(path: &Path, rows: &[T]) -> Result<(), CheckpointError> {
    let mut bytes = Vec::new();
    for (offset, row) in rows.iter().enumerate() {
        bytes.extend(encode_row(path, offset + 1, row)?);
    }
    atomic_write_bytes(path, &bytes, true)?;
    Ok(())
}

fn reject_pending(path: &Path) -> Result<(), CheckpointError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(CheckpointError::RecoveryRequired(path.to_owned())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}
