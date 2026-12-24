//! Project-scoped subagent lifecycle records and independent transcript storage.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use arbitrate_core::paths::Paths;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::atomic::ensure_dir_0700;
use crate::session::store::{
    create_standalone_at, decode_disk_message, open_private_regular, parse_header_line,
};
use crate::session::{Session, SessionError, generate_id_at, validate_id};

const INDEX_VERSION: u32 = 1;
const INDEX_LOCK: &str = "subagents.jsonl.lock";
const TRANSCRIPT: &str = "transcript.jsonl";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub prompt: u64,
    pub completion: u64,
    pub cache_hit: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Completed,
    Failed,
    Killed,
    Orphaned,
    Promoted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    schema_version: u32,
    pub sub_sid: String,
    pub ts: i64,
    #[serde(flatten)]
    kind: EventKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum EventKind {
    Started {
        parent_sid: String,
        parent_turn: u64,
        #[serde(rename = "type")]
        agent_type: String,
        description: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_path: Option<PathBuf>,
    },
    Completed {
        tokens: Tokens,
    },
    Failed {
        reason: String,
    },
    Killed,
    Orphaned,
    Promoted,
}

impl Event {
    pub fn started(
        sub_sid: String,
        ts: i64,
        parent_sid: String,
        parent_turn: u64,
        agent_type: String,
        description: String,
        worktree_path: Option<PathBuf>,
    ) -> Self {
        Self::new(
            sub_sid,
            ts,
            EventKind::Started {
                parent_sid,
                parent_turn,
                agent_type,
                description,
                worktree_path,
            },
        )
    }

    pub fn completed(sub_sid: String, ts: i64, tokens: Tokens) -> Self {
        Self::new(sub_sid, ts, EventKind::Completed { tokens })
    }

    pub fn failed(sub_sid: String, ts: i64, reason: String) -> Self {
        Self::new(sub_sid, ts, EventKind::Failed { reason })
    }

    pub fn killed(sub_sid: String, ts: i64) -> Self {
        Self::new(sub_sid, ts, EventKind::Killed)
    }

    fn new(sub_sid: String, ts: i64, kind: EventKind) -> Self {
        Self {
            schema_version: INDEX_VERSION,
            sub_sid,
            ts,
            kind,
        }
    }

    fn validate(&self) -> io::Result<()> {
        validate_id(&self.sub_sid).map_err(invalid_data)?;
        match &self.kind {
            EventKind::Started {
                parent_sid,
                agent_type,
                description,
                ..
            } => {
                validate_id(parent_sid).map_err(invalid_data)?;
                if agent_type.is_empty() || description.is_empty() {
                    return Err(invalid_data("started event requires type and description"));
                }
            }
            EventKind::Failed { reason } if reason.is_empty() => {
                return Err(invalid_data("failed event requires a reason"));
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subagent {
    pub sub_sid: String,
    pub parent_sid: String,
    pub parent_turn: u64,
    pub agent_type: String,
    pub description: String,
    pub worktree_path: Option<PathBuf>,
    pub started_at: i64,
    pub status: Status,
    pub ended_at: Option<i64>,
    pub tokens: Option<Tokens>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListFilter {
    pub parent_sid: Option<String>,
    pub status: Option<Status>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListOutcome {
    pub subagents: Vec<Subagent>,
    pub diagnostics: Vec<String>,
}

#[derive(Debug)]
pub enum Error {
    Session(SessionError),
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(error) => write!(f, "{error}"),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Session(error) => Some(error),
            Self::Io { source, .. } => Some(source),
        }
    }
}

impl From<SessionError> for Error {
    fn from(error: SessionError) -> Self {
        Self::Session(error)
    }
}

#[derive(Clone, Debug)]
pub struct SubagentStore {
    root: PathBuf,
    project: PathBuf,
    index: PathBuf,
}

impl SubagentStore {
    /// Binds child records to the parent's canonical project, independently of its cwd at spawn.
    pub fn new(paths: &Paths, project: &Path) -> Self {
        Self {
            root: paths.root().to_path_buf(),
            project: project.to_path_buf(),
            index: paths.subagents_index(project),
        }
    }

    /// Reserves a fresh, private transcript directory without touching the parent session.
    pub fn allocate(&self, parent: &str, now: i64) -> Result<String, Error> {
        for _ in 0..8 {
            let sub_sid = generate_id_at(now)?;
            let dir = self.child_dir(parent, &sub_sid)?;
            let container = dir.parent().expect("child directory has a parent");
            let container = self.directory(container, true)?;
            let target = container.join(&sub_sid);
            match private_dir_builder().create(&target) {
                Ok(()) => return Ok(sub_sid),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(at(&target, error)),
            }
        }
        Err(at(
            &self.index,
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate a fresh subagent id",
            ),
        ))
    }

    /// Appends a complete v1 event under the stable project index lock.
    pub fn append_event(&self, event: &Event) -> Result<(), Error> {
        if event.schema_version != INDEX_VERSION {
            return Err(at(
                &self.index,
                invalid_data("unsupported subagent event version"),
            ));
        }
        event.validate().map_err(|error| at(&self.index, error))?;
        let mut encoded =
            serde_json::to_vec(event).map_err(|error| at(&self.index, invalid_data(error)))?;
        encoded.push(b'\n');
        let directory = self.directory(self.index.parent().expect("index has a parent"), true)?;
        let path = directory.join("subagents.jsonl");
        let lock_path = directory.join(INDEX_LOCK);
        let lock = IndexLock(
            open_private_regular(&lock_path, true).map_err(|error| at(&lock_path, error))?,
        );
        lock.0.lock().map_err(|error| at(&lock_path, error))?;
        let mut file = open_private_regular(&path, true).map_err(|error| at(&path, error))?;
        append_locked(&mut file, &encoded).map_err(|error| at(&path, error))
    }

    /// Reads the latest committed index projection without creating files or locks.
    pub fn list_project(&self, filter: &ListFilter) -> Result<ListOutcome, Error> {
        let dir = self.index.parent().expect("index has a parent");
        let path = match self.directory(dir, false) {
            Ok(dir) => dir.join("subagents.jsonl"),
            Err(error) if is_missing(&error) => return Ok(ListOutcome::default()),
            Err(error) => return Err(error),
        };
        let file = match open_private_regular(&path, false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(ListOutcome::default());
            }
            Err(error) => return Err(at(&path, error)),
        };
        let mut outcome = ListOutcome::default();
        let mut rows = HashMap::new();
        let mut order = Vec::new();
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut line_no = 0;
        while read_line(&mut reader, &mut line).map_err(|error| at(&path, error))? != 0 {
            if !line.ends_with(b"\n") {
                break;
            }
            line_no += 1;
            let Some(version) = indexed_version(&line) else {
                continue;
            };
            if !version.is_supported() {
                outcome
                    .diagnostics
                    .push(format!("{}:{line_no}: {version}", path.display()));
                continue;
            }
            let Ok(event) = serde_json::from_slice::<Event>(&line) else {
                continue;
            };
            if event.validate().is_err() {
                continue;
            }
            let new_start =
                matches!(event.kind, EventKind::Started { .. }).then(|| event.sub_sid.clone());
            match apply_event(&mut rows, event) {
                Ok(true) => order.extend(new_start),
                Ok(false) => {}
                Err(error) => outcome
                    .diagnostics
                    .push(format!("{}:{line_no}: {error}", path.display())),
            }
        }
        outcome.subagents = order
            .into_iter()
            .filter_map(|sid| rows.remove(&sid))
            .filter(|row| {
                filter
                    .parent_sid
                    .as_ref()
                    .is_none_or(|id| row.parent_sid == *id)
                    && filter.status.is_none_or(|status| row.status == status)
            })
            .collect();
        outcome
            .subagents
            .sort_by_key(|row| std::cmp::Reverse(row.started_at));
        Ok(outcome)
    }

    /// Publishes the child's transcript once, within its independently allocated directory.
    pub fn save_transcript(
        &self,
        parent: &str,
        session: &mut Session,
        now: i64,
    ) -> Result<(), Error> {
        let dir = self.child_dir(parent, &session.id)?;
        let path = self.directory(&dir, false)?.join(TRANSCRIPT);
        create_standalone_at(&path, session, now)?;
        Ok(())
    }

    /// Returns the last nonempty assistant body in the committed transcript prefix.
    pub fn last_assistant(&self, parent: &str, sub_sid: &str) -> Result<Option<String>, Error> {
        let dir = self.child_dir(parent, sub_sid)?;
        let path = match self.directory(&dir, false) {
            Ok(dir) => dir.join(TRANSCRIPT),
            Err(error) if is_missing(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let file = match open_private_regular(&path, false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(at(&path, error)),
        };
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        read_line(&mut reader, &mut line).map_err(|error| at(&path, error))?;
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        let header = parse_header_line(&line, Some(sub_sid))?;
        let mut last = None;
        for _ in 0..header.committed_message_count {
            if read_line(&mut reader, &mut line).map_err(|error| at(&path, error))? == 0 {
                break;
            }
            if let Ok(message) = decode_disk_message(&line)
                && message.role == "assistant"
                && !message.content.is_empty()
            {
                last = Some(message.content);
            }
        }
        Ok(last)
    }

    fn child_dir(&self, parent: &str, sub_sid: &str) -> Result<PathBuf, Error> {
        validate_id(parent)?;
        validate_id(sub_sid)?;
        Paths::from_root(self.root.clone())
            .subagent_session_dir(&self.project, parent, sub_sid)
            .map_err(SessionError::from)
            .map_err(Error::from)
    }

    fn directory(&self, path: &Path, create: bool) -> Result<PathBuf, Error> {
        let root = &self.root;
        let relative = path
            .strip_prefix(root)
            .expect("store paths are under the state root");
        if create {
            ensure_dir_0700(root).map_err(|error| at(root, error))?;
        }
        let mut physical = fs::canonicalize(root).map_err(|error| at(root, error))?;
        for component in relative.components() {
            physical.push(component);
            if create
                && let Err(error) = private_dir_builder().create(&physical)
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(at(&physical, error));
            }
            let metadata = fs::symlink_metadata(&physical).map_err(|error| at(&physical, error))?;
            if !metadata.is_dir() || is_link(&metadata) {
                return Err(at(
                    &physical,
                    invalid_data("expected a directory without links"),
                ));
            }
        }
        if fs::canonicalize(&physical).map_err(|error| at(&physical, error))? != physical {
            return Err(at(
                &physical,
                invalid_data("subagent directory changed during resolution"),
            ));
        }
        Ok(physical)
    }
}

/// Applies one event in file order. A first terminal transition is immutable.
pub fn apply_event(rows: &mut HashMap<String, Subagent>, event: Event) -> Result<bool, String> {
    let Event {
        sub_sid, ts, kind, ..
    } = event;
    let (status, tokens, reason) = match kind {
        EventKind::Started {
            parent_sid,
            parent_turn,
            agent_type,
            description,
            worktree_path,
        } => {
            use std::collections::hash_map::Entry;

            let Entry::Vacant(entry) = rows.entry(sub_sid.clone()) else {
                return Ok(false);
            };
            entry.insert(Subagent {
                sub_sid,
                parent_sid,
                parent_turn,
                agent_type,
                description,
                worktree_path,
                started_at: ts,
                status: Status::Active,
                ended_at: None,
                tokens: None,
                reason: None,
            });
            return Ok(true);
        }
        EventKind::Completed { tokens } => (Status::Completed, Some(tokens), None),
        EventKind::Failed { reason } => (Status::Failed, None, Some(reason)),
        EventKind::Killed => (Status::Killed, None, None),
        EventKind::Orphaned => (Status::Orphaned, None, None),
        EventKind::Promoted => (Status::Promoted, None, None),
    };
    let Some(row) = rows.get_mut(&sub_sid) else {
        return Ok(false);
    };
    if row.status != Status::Active {
        return Err(format!(
            "ignored duplicate or conflicting terminal event for {sub_sid}"
        ));
    }
    row.status = status;
    row.ended_at = Some(ts);
    row.tokens = tokens;
    row.reason = reason;
    Ok(true)
}

struct IndexLock(File);

impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

enum IndexedVersion {
    Missing,
    Present(Value),
}

impl IndexedVersion {
    fn is_supported(&self) -> bool {
        matches!(self, Self::Present(value) if value.as_u64() == Some(u64::from(INDEX_VERSION)))
    }
}

impl fmt::Display for IndexedVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => write!(f, "missing subagent index schema_version"),
            Self::Present(value) => write!(f, "unsupported subagent index schema_version {value}"),
        }
    }
}

fn indexed_version(line: &[u8]) -> Option<IndexedVersion> {
    let Value::Object(mut object) = serde_json::from_slice(line).ok()? else {
        return None;
    };
    Some(
        object
            .remove("schema_version")
            .map_or(IndexedVersion::Missing, IndexedVersion::Present),
    )
}

fn append_locked(file: &mut File, encoded: &[u8]) -> io::Result<()> {
    let mut reader = BufReader::new(&mut *file);
    let mut line = Vec::new();
    let mut committed = 0;
    let mut known_version = false;
    let mut line_no = 0;
    while read_line(&mut reader, &mut line)? != 0 {
        if !line.ends_with(b"\n") {
            break;
        }
        committed += line.len() as u64;
        line_no += 1;
        if let Some(version) = indexed_version(&line) {
            if !version.is_supported() {
                return Err(invalid_data(format!("line {line_no}: {version}")));
            }
            known_version = true;
        }
    }
    let size = committed + line.len() as u64;
    if size != 0 && !known_version {
        // The writer always emits schema_version first. An interrupted first write is recoverable
        // once its version marker is identifiable, even if it never reached the commit newline.
        let rust_tail = committed == 0
            && indexed_version(&line).map_or_else(
                || line.starts_with(b"{\"schema_version\":1,"),
                |version| version.is_supported(),
            );
        if !rust_tail {
            return Err(invalid_data("cannot confirm a Rust v1 subagent index"));
        }
    }
    if size != committed {
        file.set_len(committed)?;
    }
    file.seek(SeekFrom::Start(committed))?;
    if let Err(error) = file.write_all(encoded) {
        if let Err(rollback) = file.set_len(committed) {
            return Err(io::Error::other(format!(
                "{error}; index rollback failed: {rollback}"
            )));
        }
        return Err(error);
    }
    Ok(())
}

fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<usize> {
    line.clear();
    reader.read_until(b'\n', line)
}

fn private_dir_builder() -> fs::DirBuilder {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    }
    #[cfg(not(unix))]
    {
        fs::DirBuilder::new()
    }
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & crate::assets::FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn is_missing(error: &Error) -> bool {
    matches!(error, Error::Io { source, .. } if source.kind() == io::ErrorKind::NotFound)
}

fn at(path: &Path, source: io::Error) -> Error {
    Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn invalid_data(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}
