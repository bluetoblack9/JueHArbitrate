//! Project-scoped subagent lifecycle records and independent transcript storage.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use arbitrate_core::paths::Paths;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::atomic::ensure_dir_0700;
use crate::session::store::{
    SessionLockProbe, create_standalone_at, decode_disk_message, open_private_regular,
    parse_header_line, parse_strict_bytes,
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
        #[serde(default, skip_serializing_if = "is_false")]
        background: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resumed_from: Option<String>,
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
    Notified,
}

fn is_false(value: &bool) -> bool {
    !*value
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
                background: false,
                resumed_from: None,
            },
        )
    }

    pub fn with_background(mut self, background: bool) -> Self {
        if let EventKind::Started {
            background: ref mut slot,
            ..
        } = self.kind
        {
            *slot = background;
        }
        self
    }

    pub fn with_resumed_from(mut self, resumed_from: Option<String>) -> Self {
        if let EventKind::Started {
            resumed_from: ref mut slot,
            ..
        } = self.kind
        {
            *slot = resumed_from;
        }
        self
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

    pub fn orphaned(sub_sid: String, ts: i64) -> Self {
        Self::new(sub_sid, ts, EventKind::Orphaned)
    }

    pub fn promoted(sub_sid: String, ts: i64) -> Self {
        Self::new(sub_sid, ts, EventKind::Promoted)
    }

    pub fn notified(sub_sid: String, ts: i64) -> Self {
        Self::new(sub_sid, ts, EventKind::Notified)
    }

    fn kind_name(&self) -> &'static str {
        match self.kind {
            EventKind::Started { .. } => "started",
            EventKind::Completed { .. } => "completed",
            EventKind::Failed { .. } => "failed",
            EventKind::Killed => "killed",
            EventKind::Orphaned => "orphaned",
            EventKind::Promoted => "promoted",
            EventKind::Notified => "notified",
        }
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
                resumed_from,
                ..
            } => {
                validate_id(parent_sid).map_err(invalid_data)?;
                if agent_type.is_empty() || description.is_empty() {
                    return Err(invalid_data("started event requires type and description"));
                }
                if let Some(from) = resumed_from {
                    validate_id(from).map_err(invalid_data)?;
                    if from == &self.sub_sid {
                        return Err(invalid_data(
                            "started event resumed_from cannot equal sub_sid",
                        ));
                    }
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
    pub background: bool,
    pub resumed_from: Option<String>,
    pub notified: bool,
    pub started_at: i64,
    pub status: Status,
    pub ended_at: Option<i64>,
    pub tokens: Option<Tokens>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrphanOutcome {
    pub orphaned: Vec<String>,
    pub diagnostics: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowPush {
    pub event: String,
    pub subagent: Subagent,
}

/// Pure file-based incremental tailer over `subagents.jsonl`, decoupled from `Manager`.
#[derive(Debug)]
pub struct Follower {
    path: PathBuf,
    offset: u64,
    by_sid: HashMap<String, Subagent>,
}

impl Follower {
    /// Opens `index_path` (if present and safe) on a single handle, silently pre-folding
    /// complete `\n`-terminated v1 lines into `by_sid` without emitting initial pushes,
    /// and anchors `offset` at the last complete `\n` byte boundary.
    pub fn new(index_path: PathBuf) -> Self {
        let mut follower = Self {
            path: index_path,
            offset: 0,
            by_sid: HashMap::new(),
        };
        if let Ok(file) = open_private_regular(&follower.path, false) {
            let mut reader = BufReader::new(file);
            let mut line = Vec::new();
            while matches!(read_line(&mut reader, &mut line), Ok(n) if n != 0) {
                if !line.ends_with(b"\n") {
                    break;
                }
                follower.offset += line.len() as u64;
                if let Some(event) = decode_valid_v1_event(&line) {
                    let _ = apply_event(&mut follower.by_sid, event);
                }
            }
        }
        follower
    }

    /// Reads newly committed `\n`-terminated v1 events since the last poll.
    /// Tolerates missing/non-regular files without mutating `offset`, refolds from start
    /// on truncation, and leaves trailing partial lines unconsumed for the next poll.
    pub fn poll(&mut self) -> Vec<FollowPush> {
        let mut file = match open_private_regular(&self.path, false) {
            Ok(file) => file,
            Err(_) => return Vec::new(),
        };
        let Ok(file_len) = file.metadata().map(|m| m.len()) else {
            return Vec::new();
        };
        if file_len < self.offset {
            self.offset = 0;
            self.by_sid.clear();
        }
        if file_len == self.offset {
            return Vec::new();
        }
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut pushes = Vec::new();
        while matches!(read_line(&mut reader, &mut line), Ok(n) if n != 0) {
            if !line.ends_with(b"\n") {
                break;
            }
            self.offset += line.len() as u64;
            let Some(event) = decode_valid_v1_event(&line) else {
                continue;
            };
            let kind_name = event.kind_name();
            let sid = event.sub_sid.clone();
            if matches!(apply_event(&mut self.by_sid, event), Ok(true))
                && let Some(sub) = self.by_sid.get(&sid)
            {
                pushes.push(FollowPush {
                    event: kind_name.to_owned(),
                    subagent: sub.clone(),
                });
            }
        }
        pushes
    }
}

fn decode_valid_v1_event(line: &[u8]) -> Option<Event> {
    let version = indexed_version(line)?;
    if !version.is_supported() {
        return None;
    }
    let event = serde_json::from_slice::<Event>(line).ok()?;
    event.validate().ok()?;
    Some(event)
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

    /// Returns the project's `subagents.jsonl` path for read-only consumers such as [`Follower`].
    pub fn index_path(&self) -> &Path {
        &self.index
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
        let mut encoded = Vec::new();
        encode_event(event, &mut encoded).map_err(|error| at(&self.index, error))?;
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
        Self::list_index(file, &path, filter)
    }

    fn list_index(file: impl Read, path: &Path, filter: &ListFilter) -> Result<ListOutcome, Error> {
        let mut outcome = ListOutcome::default();
        let mut rows = HashMap::new();
        let mut order = Vec::new();
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut line_no = 0;
        while read_line(&mut reader, &mut line).map_err(|error| at(path, error))? != 0 {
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

    /// Returns the expected location for diagnostics without opening a transcript.
    pub fn transcript_path(&self, parent: &str, sub_sid: &str) -> Result<PathBuf, Error> {
        Ok(self.child_dir(parent, sub_sid)?.join(TRANSCRIPT))
    }

    /// Strictly loads a child transcript for continuation, verifying directory ancestry,
    /// regular non-link file identity, v1 header/ID, committed prefix and tail integrity,
    /// and repairing trailing unpaired tool calls in memory without modifying disk.
    pub fn load_transcript(&self, parent: &str, sub_sid: &str) -> Result<Session, Error> {
        let dir = self.child_dir(parent, sub_sid)?;
        let path = self.directory(&dir, false)?.join(TRANSCRIPT);
        let mut file = open_private_regular(&path, false).map_err(|error| at(&path, error))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| at(&path, error))?;
        let mut session = parse_strict_bytes(&bytes, Some(sub_sid))?;
        session.repair();
        Ok(session)
    }

    /// Reconciles dangling `Active` rows against D08 parent session locks.
    /// Rows belonging to `own_parent_sid` are always orphaned (avoiding same-process
    /// `try_lock` self-collision); other parents are probed once per unique `parent_sid`.
    pub fn reconcile_orphans(
        &self,
        own_parent_sid: Option<&str>,
        mut probe: impl FnMut(&str) -> SessionLockProbe,
        now: i64,
    ) -> Result<OrphanOutcome, Error> {
        let filter = ListFilter {
            parent_sid: None,
            status: Some(Status::Active),
        };
        let list = self.list_project(&filter)?;
        let mut outcome = OrphanOutcome {
            orphaned: Vec::new(),
            diagnostics: list.diagnostics,
        };
        let mut cache: HashMap<String, bool> = HashMap::new();
        let mut candidates = Vec::new();
        for row in list.subagents {
            let should_orphan = if own_parent_sid.is_some_and(|own| own == row.parent_sid) {
                true
            } else if let Some(&cached) = cache.get(&row.parent_sid) {
                cached
            } else {
                let mark = match probe(&row.parent_sid) {
                    SessionLockProbe::Inactive => true,
                    SessionLockProbe::Alive => false,
                    SessionLockProbe::Error(error) => {
                        outcome
                            .diagnostics
                            .push(format!("probe session lock {}: {error}", row.parent_sid));
                        false
                    }
                };
                cache.insert(row.parent_sid.clone(), mark);
                mark
            };
            if should_orphan {
                candidates.push(row.sub_sid);
            }
        }
        if candidates.is_empty() {
            return Ok(outcome);
        }

        // Another startup can reconcile these same rows while we probe their parents.
        // Recheck the active rows under the writer's project lock before appending.
        let directory = self.directory(self.index.parent().expect("index has a parent"), false)?;
        let lock_path = directory.join(INDEX_LOCK);
        let _lock = lock_for_reconciliation(&lock_path)?;
        let path = directory.join("subagents.jsonl");
        let mut file = open_private_regular(&path, true).map_err(|error| at(&path, error))?;
        let still_active: HashSet<_> = Self::list_index(&mut file, &path, &filter)?
            .subagents
            .into_iter()
            .map(|row| row.sub_sid)
            .collect();
        let mut encoded = Vec::new();
        for sid in candidates {
            if still_active.contains(&sid) {
                encode_event(&Event::orphaned(sid.clone(), now), &mut encoded)
                    .map_err(|error| at(&path, error))?;
                outcome.orphaned.push(sid);
            }
        }
        if !encoded.is_empty() {
            file.rewind().map_err(|error| at(&path, error))?;
            append_locked(&mut file, &encoded).map_err(|error| at(&path, error))?;
        }
        Ok(outcome)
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

/// Applies one event in file order. A first terminal transition is immutable,
/// except `Completed -> Promoted` which preserves recorded tokens.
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
            background,
            resumed_from,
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
                background,
                resumed_from,
                notified: false,
                started_at: ts,
                status: Status::Active,
                ended_at: None,
                tokens: None,
                reason: None,
            });
            return Ok(true);
        }
        EventKind::Notified => {
            if let Some(row) = rows.get_mut(&sub_sid) {
                row.notified = true;
            }
            return Ok(false);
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
    let allowed = row.status == Status::Active
        || (row.status == Status::Completed && status == Status::Promoted);
    if !allowed {
        return Err(format!(
            "ignored duplicate or conflicting terminal event for {sub_sid}"
        ));
    }
    row.status = status;
    row.ended_at = Some(ts);
    if let Some(tokens) = tokens {
        row.tokens = Some(tokens);
    }
    if let Some(reason) = reason {
        row.reason = Some(reason);
    }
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

fn encode_event(event: &Event, encoded: &mut Vec<u8>) -> io::Result<()> {
    serde_json::to_writer(&mut *encoded, event).map_err(invalid_data)?;
    encoded.push(b'\n');
    Ok(())
}

fn lock_for_reconciliation(path: &Path) -> Result<IndexLock, Error> {
    const RETRY_DELAY: Duration = Duration::from_millis(10);
    const TIMEOUT: Duration = Duration::from_secs(1);
    let file = open_private_regular(path, true).map_err(|error| at(path, error))?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(IndexLock(file)),
            Err(TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(at(
                        path,
                        io::Error::new(io::ErrorKind::TimedOut, "subagent index lock is busy"),
                    ));
                }
                std::thread::sleep(remaining.min(RETRY_DELAY));
            }
            Err(TryLockError::Error(error)) => return Err(at(path, error)),
        }
    }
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
