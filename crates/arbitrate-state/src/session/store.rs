//! Single-writer session store, standalone transcript I/O, and 4-mode recovery.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use arbitrate_core::paths::{Paths, home_from};
use arbitrate_core::types::{Message, Usage};

#[cfg(windows)]
use crate::assets::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT};
use crate::atomic::{ensure_dir_0700, unix_now_secs, write_atomic_0600, write_atomic_with_rename};

use super::model::{
    DiskMessage, ENV_SESSIONS_DIR, SCHEMA_VERSION, Session, SessionError, SessionHeader,
    SessionInfo, validate_id,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadWarning {
    UncommittedTailIgnored {
        complete_lines: usize,
    },
    UncommittedTailSkippedReadonly {
        complete_lines: usize,
        had_corrupt_or_truncated_tail: bool,
    },
    UncommittedTailTruncated {
        complete_lines: usize,
        had_corrupt_or_truncated_tail: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct LoadOutcome {
    pub session: Session,
    pub warnings: Vec<LoadWarning>,
}

#[derive(Debug)]
pub struct ResumeOutcome {
    pub writer: SessionWriter,
    pub warnings: Vec<LoadWarning>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageResult {
    pub raw_messages: Vec<String>,
    pub has_more: bool,
}

#[derive(Debug)]
pub struct SessionLoadError {
    pub id: String,
    pub error: SessionError,
}

#[derive(Debug)]
pub struct SessionMetadataMut<'a> {
    pub model: &'a mut String,
    pub yolo: &'a mut bool,
    pub plan: &'a mut bool,
    pub goal: &'a mut String,
    pub cwd: &'a mut String,
    pub system_prompt: &'a mut String,
    pub turns: &'a mut u64,
    pub tool_calls: &'a mut u64,
    pub usage: &'a mut Usage,
    pub cumulative_cost_usd: &'a mut f64,
    pub parent_id: &'a mut String,
    pub effort: &'a mut String,
    pub tools: &'a mut Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// Resolves the managed sessions directory from environment variables without disk I/O.
    pub fn resolve() -> Result<Self, SessionError> {
        let seek_sessions_dir = std::env::var(ENV_SESSIONS_DIR).ok();
        let seek_home = std::env::var(arbitrate_core::paths::ENV_HOME).ok();
        let os_home = std::env::home_dir();
        Self::resolve_from(
            seek_sessions_dir.as_deref(),
            seek_home.as_deref(),
            os_home.as_deref(),
        )
    }

    /// Purely resolves the managed sessions directory from injected env values without disk I/O.
    pub fn resolve_from(
        seek_sessions_dir: Option<&str>,
        seek_home: Option<&str>,
        os_home: Option<&Path>,
    ) -> Result<Self, SessionError> {
        if let Some(dir) = seek_sessions_dir
            && !dir.is_empty()
        {
            return Self::at(PathBuf::from(dir));
        }
        let root = home_from(seek_home, os_home)?;
        Ok(Self {
            dir: Paths::from_root(root).sessions(),
        })
    }

    /// Creates a `Store` pointing at `dir` without performing any disk I/O.
    pub fn at(dir: impl Into<PathBuf>) -> Result<Self, SessionError> {
        let dir = dir.into();
        if dir.as_os_str().is_empty() {
            return Err(SessionError::EmptyPath);
        }
        Ok(Self { dir })
    }

    /// Explicitly creates the sessions directory (mode `0700` on Unix).
    pub fn ensure_dir(&self) -> Result<(), SessionError> {
        ensure_dir_0700(&self.dir).map_err(|source| SessionError::Io {
            path: self.dir.clone(),
            source,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn abs_dir(&self) -> Result<PathBuf, SessionError> {
        std::path::absolute(&self.dir).map_err(|source| SessionError::Io {
            path: self.dir.clone(),
            source,
        })
    }

    fn jsonl_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }

    fn prepare_new_session_target(
        &self,
        session: &Session,
    ) -> Result<(PathBuf, SessionLock), SessionError> {
        validate_id(&session.id)?;
        session.to_header().validate(Some(&session.id))?;

        let abs_dir = self.abs_dir()?;
        ensure_dir_0700(&abs_dir).map_err(|source| SessionError::Io {
            path: abs_dir.clone(),
            source,
        })?;

        let lock_path = abs_dir.join(format!("{}.lock", session.id));
        let jsonl_path = abs_dir.join(format!("{}.jsonl", session.id));
        let lock_file = acquire_session_lock(&session.id, &lock_path, true)?;

        let exists = jsonl_path.try_exists().map_err(|source| SessionError::Io {
            path: jsonl_path.clone(),
            source,
        })?;
        if exists {
            return Err(SessionError::AlreadyExists {
                id: session.id.clone(),
            });
        }

        Ok((jsonl_path, lock_file))
    }

    /// Creates a new managed session under an exclusive `<id>.lock` and atomically publishes Line 1.
    pub fn create(&self, mut session: Session) -> Result<SessionWriter, SessionError> {
        let (jsonl_path, lock_file) = self.prepare_new_session_target(&session)?;

        let needs_rewrite = !session.messages.is_empty();
        session.committed_message_count = 0;
        let header = session.to_header();
        let mut line = serde_json::to_string(&header)
            .map_err(|e| SessionError::InvalidHeader(e.to_string()))?;
        line.push('\n');

        write_atomic_0600(&jsonl_path, line.as_bytes()).map_err(|source| SessionError::Io {
            path: jsonl_path.clone(),
            source,
        })?;

        let bound_id = session.id.clone();
        Ok(SessionWriter {
            bound_id,
            jsonl_path,
            session,
            _lock_file: lock_file,
            needs_rewrite,
        })
    }

    /// Creates a new managed session under an exclusive `<id>.lock` and atomically publishes
    /// Line 1 together with all pre-populated messages as committed history.
    pub fn create_committed_at(
        &self,
        session: Session,
        now_unix: i64,
    ) -> Result<SessionWriter, SessionError> {
        self.create_committed_at_with(session, now_unix, write_atomic_0600)
    }

    pub(crate) fn create_committed_at_with<F>(
        &self,
        mut session: Session,
        now_unix: i64,
        publish: F,
    ) -> Result<SessionWriter, SessionError>
    where
        F: FnOnce(&Path, &[u8]) -> io::Result<()>,
    {
        // Validate ID, header, and all pre-populated messages purely in memory BEFORE creating
        // the sessions directory or `<id>.lock`, preventing invalid payloads from touching disk.
        validate_id(&session.id)?;
        let snapshot = stage_session_snapshot(&session, Some(&session.id), now_unix)?;
        let (jsonl_path, lock_file) = self.prepare_new_session_target(&session)?;
        publish(&jsonl_path, &snapshot).map_err(|source| SessionError::Io {
            path: jsonl_path.clone(),
            source,
        })?;
        session.updated_at = now_unix;
        session.committed_message_count = session.messages.len();
        let bound_id = session.id.clone();
        Ok(SessionWriter {
            bound_id,
            jsonl_path,
            session,
            _lock_file: lock_file,
            needs_rewrite: false,
        })
    }

    /// Opens an existing managed session for persistent writing under `<id>.lock`,
    /// atomically truncating any uncommitted tail and normalizing missing trailing LF.
    pub fn open_for_resume(&self, id: &str) -> Result<ResumeOutcome, SessionError> {
        validate_id(id)?;
        let abs_dir = self.abs_dir()?;
        let lock_path = abs_dir.join(format!("{id}.lock"));
        let jsonl_path = abs_dir.join(format!("{id}.jsonl"));

        let lock_file = match acquire_session_lock(id, &lock_path, false) {
            Ok(file) => file,
            Err(SessionError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                let exists = jsonl_path.try_exists().map_err(|source| SessionError::Io {
                    path: jsonl_path.clone(),
                    source,
                })?;
                if !exists {
                    return Err(SessionError::NotFound { path: jsonl_path });
                }
                acquire_session_lock(id, &lock_path, true)?
            }
            Err(err) => return Err(err),
        };

        let bytes = read_session_bytes(&jsonl_path)?;
        let parsed = parse_session_bytes(&bytes, Some(id))?;
        let has_tail = parsed.tail_complete_lines > 0 || parsed.tail_has_corrupt_or_truncated;

        if has_tail || !parsed.committed_ends_with_nl {
            let mut normalized = Vec::with_capacity(parsed.committed_prefix_end + 1);
            normalized.extend_from_slice(&bytes[..parsed.committed_prefix_end]);
            if !parsed.committed_ends_with_nl {
                normalized.push(b'\n');
            }
            write_atomic_0600(&jsonl_path, &normalized).map_err(|source| SessionError::Io {
                path: jsonl_path.clone(),
                source,
            })?;
        }

        let warnings = if has_tail {
            vec![LoadWarning::UncommittedTailTruncated {
                complete_lines: parsed.tail_complete_lines,
                had_corrupt_or_truncated_tail: parsed.tail_has_corrupt_or_truncated,
            }]
        } else {
            Vec::new()
        };

        let session = Session::from_parts(parsed.header, parsed.committed_messages);
        Ok(ResumeOutcome {
            writer: SessionWriter {
                bound_id: id.to_string(),
                jsonl_path,
                session,
                _lock_file: lock_file,
                needs_rewrite: false,
            },
            warnings,
        })
    }

    /// Strictly loads a managed session without acquiring a lock or touching disk.
    pub fn load(&self, id: &str) -> Result<LoadOutcome, SessionError> {
        validate_id(id)?;
        let path = self.jsonl_path(id);
        load_strict_path(&path, Some(id))
    }

    /// Loads only the committed prefix without writing or cleaning any uncommitted/torn tail.
    pub fn load_committed_prefix_readonly(&self, id: &str) -> Result<LoadOutcome, SessionError> {
        validate_id(id)?;
        let path = self.jsonl_path(id);
        let bytes = read_session_bytes(&path)?;
        let parsed = parse_session_bytes(&bytes, Some(id))?;
        let has_tail = parsed.tail_complete_lines > 0 || parsed.tail_has_corrupt_or_truncated;
        let warnings = if has_tail {
            vec![LoadWarning::UncommittedTailSkippedReadonly {
                complete_lines: parsed.tail_complete_lines,
                had_corrupt_or_truncated_tail: parsed.tail_has_corrupt_or_truncated,
            }]
        } else {
            Vec::new()
        };
        Ok(LoadOutcome {
            session: Session::from_parts(parsed.header, parsed.committed_messages),
            warnings,
        })
    }

    /// Reads and validates only Line 1 header for a managed session without reading message lines.
    pub fn load_header(&self, id: &str) -> Result<SessionHeader, SessionError> {
        validate_id(id)?;
        let path = self.jsonl_path(id);
        let file = File::open(&path).map_err(|source| map_read_open_error(&path, source))?;
        let mut reader = BufReader::new(file);
        let mut line1 = Vec::new();
        reader
            .read_until(b'\n', &mut line1)
            .map_err(|source| SessionError::Io {
                path: path.clone(),
                source,
            })?;
        let trimmed = strip_line_end(&line1);
        parse_header_line(trimmed, Some(id))
    }

    /// Lock-free message pagination: validates header and all committed lines, shows valid
    /// uncommitted records (even without trailing LF at EOF), and skips only unfinished
    /// uncommitted JSON at EOF without LF. Other invalid records are errors.
    pub fn read_messages_page(
        &self,
        id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<PageResult, SessionError> {
        validate_id(id)?;
        if limit == 0 {
            return Err(SessionError::InvalidPagination { offset, limit });
        }
        let path = self.jsonl_path(id);
        let bytes = read_session_bytes(&path)?;
        let lines = split_jsonl_lines(&bytes);
        let Some(header_line) = lines.first() else {
            return Err(SessionError::InvalidHeader(
                "empty session file".to_string(),
            ));
        };
        let header = parse_header_line(header_line.content, Some(id))?;
        let msg_lines = &lines[1..];
        let committed = header.committed_message_count;
        if msg_lines.len() < committed {
            return Err(SessionError::CommittedCountOutOfBounds {
                committed,
                actual: msg_lines.len(),
            });
        }

        let mut raw_messages = Vec::with_capacity(msg_lines.len());
        for (idx, line) in msg_lines.iter().enumerate() {
            let is_committed = idx < committed;
            let line_error = |reason| {
                if is_committed {
                    SessionError::InvalidMessage {
                        line: line.line_number,
                        reason,
                    }
                } else {
                    SessionError::CorruptTail {
                        line: line.line_number,
                        reason,
                    }
                }
            };
            let disk: DiskMessage = match serde_json::from_slice(line.content) {
                Ok(disk) => disk,
                Err(err) if !is_committed && !line.has_newline && err.is_eof() => {
                    // An unfinished append may end inside a code point. An invalid sequence
                    // earlier in the line cannot be completed by a later write.
                    if let Err(utf8) = std::str::from_utf8(line.content)
                        && utf8.error_len().is_some()
                    {
                        return Err(line_error(utf8.to_string()));
                    }
                    continue;
                }
                Err(err) => return Err(line_error(err.to_string())),
            };
            if let Err(err) = disk.validate(line.line_number) {
                return Err(if is_committed {
                    err
                } else {
                    line_error(err.to_string())
                });
            }
            let text =
                std::str::from_utf8(line.content).map_err(|err| line_error(err.to_string()))?;
            raw_messages.push(text.to_string());
        }

        let total = raw_messages.len();
        if offset >= total {
            return Ok(PageResult {
                raw_messages: Vec::new(),
                has_more: false,
            });
        }
        let end = total.min(offset.saturating_add(limit));
        let page = raw_messages[offset..end].to_vec();
        Ok(PageResult {
            raw_messages: page,
            has_more: end < total,
        })
    }

    /// Lists valid session headers sorted by `updated_at` descending, then `id` ascending,
    /// collecting header errors separately.
    pub fn list(&self) -> Result<(Vec<SessionInfo>, Vec<SessionLoadError>), SessionError> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok((Vec::new(), Vec::new()));
            }
            Err(source) => {
                return Err(SessionError::Io {
                    path: self.dir.clone(),
                    source,
                });
            }
        };

        let mut infos = Vec::new();
        let mut errors = Vec::new();
        for entry_res in entries {
            let entry = entry_res.map_err(|source| SessionError::Io {
                path: self.dir.clone(),
                source,
            })?;
            let file_type = entry.file_type().map_err(|source| SessionError::Io {
                path: entry.path(),
                source,
            })?;
            if file_type.is_dir() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let Some(stem) = name.strip_suffix(".jsonl") else {
                continue;
            };
            match self.load_header(stem) {
                Ok(header) => infos.push(SessionInfo::from(&header)),
                Err(error) => errors.push(SessionLoadError {
                    id: stem.to_string(),
                    error,
                }),
            }
        }

        infos.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        errors.sort_by(|a, b| a.id.cmp(&b.id));
        Ok((infos, errors))
    }

    /// Selects the most recently updated valid session header ID without reading message tails.
    pub fn latest_id(&self) -> Result<Option<String>, SessionError> {
        let (infos, _errors) = self.list()?;
        Ok(infos.into_iter().next().map(|info| info.id))
    }

    /// Selects `latest_id` and strictly loads it without falling back to other IDs on failure.
    pub fn latest(&self) -> Result<Option<LoadOutcome>, SessionError> {
        let Some(id) = self.latest_id()? else {
            return Ok(None);
        };
        self.load(&id).map(Some)
    }

    /// Selects `latest_id` and reads its committed prefix read-only without falling back on error.
    pub fn latest_readonly(&self) -> Result<Option<LoadOutcome>, SessionError> {
        let Some(id) = self.latest_id()? else {
            return Ok(None);
        };
        self.load_committed_prefix_readonly(&id).map(Some)
    }

    /// Lists non-forked sessions belonging to `project_id`, sorted oldest first (`updated_at` asc).
    pub fn list_project(&self, project_id: &str) -> Result<Vec<SessionInfo>, SessionError> {
        let (infos, _errors) = self.list()?;
        let mut matching: Vec<SessionInfo> = infos
            .into_iter()
            .filter(|info| {
                info.parent_id.is_empty()
                    && !info.cwd.is_empty()
                    && arbitrate_core::paths::project_id(Path::new(&info.cwd)) == project_id
            })
            .collect();
        matching.sort_by(|a, b| {
            a.updated_at
                .cmp(&b.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(matching)
    }

    /// Non-blocking D08 liveness probe for `<store.dir>/<id>.lock`.
    /// Never creates `.lock` files and rejects symlinks, directories, FIFOs, and multi-hardlinks.
    pub fn probe_session_lock(&self, id: &str) -> SessionLockProbe {
        if let Err(err) = validate_id(id) {
            return SessionLockProbe::Error(io::Error::new(
                io::ErrorKind::InvalidInput,
                err.to_string(),
            ));
        }
        let lock_path = self.dir.join(format!("{id}.lock"));
        let file = match open_private_regular(&lock_path, false) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return SessionLockProbe::Inactive;
            }
            Err(err) => return SessionLockProbe::Error(err),
        };
        match file.try_lock_shared() {
            Ok(()) => {
                let _ = file.unlock();
                SessionLockProbe::Inactive
            }
            Err(std::fs::TryLockError::WouldBlock) => SessionLockProbe::Alive,
            Err(std::fs::TryLockError::Error(err)) => SessionLockProbe::Error(err),
        }
    }
}

/// Result of non-blocking D08 parent session lock liveness probing.
#[derive(Debug)]
pub enum SessionLockProbe {
    /// Another open file description / handle holds an exclusive lock on `<id>.lock`.
    Alive,
    /// No active owner holds `<id>.lock` (lock file missing or shared lock acquired).
    Inactive,
    /// Invalid session ID, unsafe non-regular file (link/dir/FIFO), or OS error.
    Error(io::Error),
}

#[derive(Debug)]
pub struct SessionWriter {
    bound_id: String,
    jsonl_path: PathBuf,
    session: Session,
    _lock_file: SessionLock,
    needs_rewrite: bool,
}

impl SessionWriter {
    pub fn id(&self) -> &str {
        &self.bound_id
    }

    pub fn path(&self) -> &Path {
        &self.jsonl_path
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Consumes this writer and transfers ownership of its D08 OS session lock.
    pub fn into_lock(self) -> SessionLock {
        self._lock_file
    }

    pub fn update_metadata<F: FnOnce(SessionMetadataMut<'_>)>(&mut self, f: F) {
        f(SessionMetadataMut {
            model: &mut self.session.model,
            yolo: &mut self.session.yolo,
            plan: &mut self.session.plan,
            goal: &mut self.session.goal,
            cwd: &mut self.session.cwd,
            system_prompt: &mut self.session.system_prompt,
            turns: &mut self.session.turns,
            tool_calls: &mut self.session.tool_calls,
            usage: &mut self.session.usage,
            cumulative_cost_usd: &mut self.session.cumulative_cost_usd,
            parent_id: &mut self.session.parent_id,
            effort: &mut self.session.effort,
            tools: &mut self.session.tools,
        });
    }

    pub fn set_last_predicted_next(&mut self, predicted_next: String) -> bool {
        if let Some(msg) = self
            .session
            .messages
            .iter_mut()
            .rev()
            .find(|m| m.role == "assistant")
        {
            msg.predicted_next = predicted_next;
            true
        } else {
            false
        }
    }

    /// Repairs in-memory history while preserving the disk-committed count and marking
    /// `needs_rewrite` if any message was backfilled or truncated.
    pub fn repair(&mut self) -> usize {
        let prev_committed = self.session.committed_message_count;
        let had_empty_tool = self
            .session
            .messages
            .iter()
            .any(|m| m.role == "tool" && m.content.is_empty());
        let dropped = self.session.repair();
        self.session.committed_message_count = prev_committed;
        if dropped > 0 || had_empty_tool {
            self.needs_rewrite = true;
        }
        dropped
    }

    /// Stages repaired history while retaining the old commit boundary until the
    /// next atomic save. Rejects writers with pending changes or interrupted appends.
    pub fn replace_committed_messages(
        &mut self,
        messages: Vec<Message>,
    ) -> Result<(), SessionError> {
        if self.needs_rewrite || self.session.messages.len() != self.session.committed_message_count
        {
            return Err(SessionError::AppendRecoveryRequired {
                id: self.bound_id.clone(),
            });
        }
        if self.session.messages != messages {
            self.session.messages = messages;
            self.needs_rewrite = true;
        }
        Ok(())
    }

    /// Reopens the bound JSONL file in append mode, writes and flushes `msg` as a single line,
    /// and pushes it into memory without advancing `committed_message_count`.
    pub fn append_message(&mut self, msg: Message) -> Result<(), SessionError> {
        self.append_message_with(msg, |file, bytes| {
            file.write_all(bytes)?;
            file.flush()
        })
    }

    pub fn save_atomic(&mut self) -> Result<(), SessionError> {
        self.save_atomic_at(unix_now_secs())
    }

    pub fn save_atomic_at(&mut self, now_unix: i64) -> Result<(), SessionError> {
        self.save_atomic_at_with(now_unix, write_atomic_0600)
    }

    pub(crate) fn append_message_with<F>(
        &mut self,
        msg: Message,
        write_and_flush: F,
    ) -> Result<(), SessionError>
    where
        F: FnOnce(&mut File, &[u8]) -> io::Result<()>,
    {
        if self.needs_rewrite {
            return Err(SessionError::AppendRecoveryRequired {
                id: self.bound_id.clone(),
            });
        }
        let line_num = 2 + self.session.messages.len();
        let disk = DiskMessage::from_message(&msg, line_num)?;
        let mut line = serde_json::to_string(&disk).map_err(|e| SessionError::InvalidMessage {
            line: line_num,
            reason: e.to_string(),
        })?;
        line.push('\n');

        let mut file = OpenOptions::new()
            .create(false)
            .append(true)
            .open(&self.jsonl_path)
            .map_err(|source| SessionError::Io {
                path: self.jsonl_path.clone(),
                source,
            })?;

        if let Err(source) = write_and_flush(&mut file, line.as_bytes()) {
            self.needs_rewrite = true;
            return Err(SessionError::Io {
                path: self.jsonl_path.clone(),
                source,
            });
        }

        self.session.messages.push(msg);
        Ok(())
    }

    pub(crate) fn save_atomic_at_with<F>(
        &mut self,
        now_unix: i64,
        publish: F,
    ) -> Result<(), SessionError>
    where
        F: FnOnce(&Path, &[u8]) -> io::Result<()>,
    {
        let snapshot = stage_session_snapshot(&self.session, Some(&self.bound_id), now_unix)?;
        publish(&self.jsonl_path, &snapshot).map_err(|source| SessionError::Io {
            path: self.jsonl_path.clone(),
            source,
        })?;
        self.session.updated_at = now_unix;
        self.session.committed_message_count = self.session.messages.len();
        self.needs_rewrite = false;
        Ok(())
    }
}

/// Saves a standalone transcript to `path` under a sibling `<filename>.lock`.
/// Rejects empty paths, reserved filenames, non-regular entries, and multiply linked files.
pub fn save_to(path: &Path, session: &mut Session) -> Result<(), SessionError> {
    save_to_at(path, session, unix_now_secs())
}

pub fn save_to_at(path: &Path, session: &mut Session, now_unix: i64) -> Result<(), SessionError> {
    save_to_at_with(path, session, now_unix, write_atomic_0600)
}

pub(crate) fn save_to_at_with<F>(
    path: &Path,
    session: &mut Session,
    now_unix: i64,
    publish: F,
) -> Result<(), SessionError>
where
    F: FnOnce(&Path, &[u8]) -> io::Result<()>,
{
    write_standalone_at(path, session, now_unix, false, publish)
}

/// Publishes the first child transcript under a stable sibling lock.
pub(crate) fn create_standalone_at(
    path: &Path,
    session: &mut Session,
    now_unix: i64,
) -> Result<(), SessionError> {
    write_standalone_at(path, session, now_unix, true, |path, snapshot| {
        write_atomic_with_rename(path, snapshot, 0o600, rename_exclusive)
    })
}

fn write_standalone_at(
    path: &Path,
    session: &mut Session,
    now_unix: i64,
    create_only: bool,
    publish: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
) -> Result<(), SessionError> {
    if path.as_os_str().is_empty() {
        return Err(SessionError::EmptyPath);
    }

    let (data_path, actual_name) = if create_only {
        (
            path.to_path_buf(),
            validate_standalone_filename(path, path)?,
        )
    } else {
        resolve_and_check_standalone_target(path)?
    };
    let snapshot = stage_session_snapshot(session, None, now_unix)?;

    let parent = data_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| SessionError::InvalidDestination {
            path: path.to_path_buf(),
        })?;
    if !create_only {
        ensure_dir_0700(parent).map_err(|source| SessionError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let real_parent = std::fs::canonicalize(parent).map_err(|source| SessionError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    if create_only && real_parent != parent {
        return Err(SessionError::InvalidDestination {
            path: path.to_path_buf(),
        });
    }
    let bound_data_path = real_parent.join(&actual_name);
    let lock_path = real_parent.join(format!("{actual_name}.lock"));
    let (_lock, rechecked_path) = if create_only {
        let file = open_private_regular(&lock_path, true).map_err(|source| SessionError::Io {
            path: lock_path.clone(),
            source,
        })?;
        let lock = try_lock_session_file(&session.id, &lock_path, file)?;
        match std::fs::symlink_metadata(&bound_data_path) {
            Ok(_) => {
                return Err(SessionError::AlreadyExists {
                    id: session.id.clone(),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(SessionError::Io {
                    path: bound_data_path,
                    source,
                });
            }
        }
        (lock, bound_data_path)
    } else {
        let lock = acquire_session_lock(&session.id, &lock_path, true)?;
        // Re-check under the standalone lock before publishing.
        let (rechecked_path, _) = resolve_and_check_standalone_target(&bound_data_path)?;
        (lock, rechecked_path)
    };

    publish(&rechecked_path, &snapshot).map_err(|source| {
        if create_only && source.kind() == io::ErrorKind::AlreadyExists {
            SessionError::AlreadyExists {
                id: session.id.clone(),
            }
        } else {
            SessionError::Io {
                path: rechecked_path,
                source,
            }
        }
    })?;

    session.updated_at = now_unix;
    session.committed_message_count = session.messages.len();
    Ok(())
}

/// Loads a standalone transcript with strict `load` semantics, skipping filename/ID equality
/// while still validating `header.id` canonical format and `schema_version == 1`.
pub fn load_from(path: &Path) -> Result<LoadOutcome, SessionError> {
    if path.as_os_str().is_empty() {
        return Err(SessionError::EmptyPath);
    }
    load_strict_path(path, None)
}

struct RawLine<'a> {
    line_number: usize,
    content: &'a [u8],
    raw_end: usize,
    has_newline: bool,
}

struct ParsedSession {
    header: SessionHeader,
    committed_messages: Vec<Message>,
    committed_prefix_end: usize,
    committed_ends_with_nl: bool,
    tail_complete_lines: usize,
    tail_has_corrupt_or_truncated: bool,
    first_tail_error: Option<SessionError>,
}

#[derive(Debug)]
pub struct SessionLock(File);

impl Drop for SessionLock {
    fn drop(&mut self) {
        // On Unix an inherited descriptor can keep the open file description alive until exec.
        // Explicit unlock ends ownership when the guard drops, even if that descriptor is open.
        let _ = self.0.unlock();
    }
}

fn acquire_session_lock(
    id: &str,
    lock_path: &Path,
    create: bool,
) -> Result<SessionLock, SessionError> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(create).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        opts.mode(0o600);
    }
    let file = opts.open(lock_path).map_err(|source| SessionError::Io {
        path: lock_path.to_path_buf(),
        source,
    })?;
    try_lock_session_file(id, lock_path, file)
}

fn try_lock_session_file(
    id: &str,
    lock_path: &Path,
    file: File,
) -> Result<SessionLock, SessionError> {
    match file.try_lock() {
        Ok(()) => Ok(SessionLock(file)),
        Err(std::fs::TryLockError::WouldBlock) => Err(SessionError::Locked { id: id.to_string() }),
        Err(std::fs::TryLockError::Error(source)) => Err(SessionError::Io {
            path: lock_path.to_path_buf(),
            source,
        }),
    }
}

fn map_read_open_error(path: &Path, source: io::Error) -> SessionError {
    if source.kind() == io::ErrorKind::NotFound {
        SessionError::NotFound {
            path: path.to_path_buf(),
        }
    } else {
        SessionError::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

fn read_session_bytes(path: &Path) -> Result<Vec<u8>, SessionError> {
    std::fs::read(path).map_err(|source| map_read_open_error(path, source))
}

fn strip_line_end(line: &[u8]) -> &[u8] {
    let without_nl = line.strip_suffix(b"\n").unwrap_or(line);
    without_nl.strip_suffix(b"\r").unwrap_or(without_nl)
}

fn split_jsonl_lines(bytes: &[u8]) -> Vec<RawLine<'_>> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut line_number = 1usize;
    while start < bytes.len() {
        if let Some(rel_nl) = bytes[start..].iter().position(|&b| b == b'\n') {
            let end = start + rel_nl;
            let content = bytes[start..end]
                .strip_suffix(b"\r")
                .unwrap_or(&bytes[start..end]);
            lines.push(RawLine {
                line_number,
                content,
                raw_end: end + 1,
                has_newline: true,
            });
            start = end + 1;
            line_number += 1;
        } else {
            let content = bytes[start..]
                .strip_suffix(b"\r")
                .unwrap_or(&bytes[start..]);
            lines.push(RawLine {
                line_number,
                content,
                raw_end: bytes.len(),
                has_newline: false,
            });
            break;
        }
    }
    lines
}

pub(crate) fn parse_header_line(
    line1: &[u8],
    expected_id: Option<&str>,
) -> Result<SessionHeader, SessionError> {
    if line1.is_empty() {
        return Err(SessionError::InvalidHeader(
            "empty session header".to_string(),
        ));
    }
    let text =
        std::str::from_utf8(line1).map_err(|err| SessionError::InvalidHeader(err.to_string()))?;
    match serde_json::from_str::<SessionHeader>(text) {
        Ok(header) => {
            header.validate(expected_id)?;
            Ok(header)
        }
        Err(err) => {
            if let Ok(serde_json::Value::Object(map)) =
                serde_json::from_str::<serde_json::Value>(text)
                && let Some(ver) = map.get("schema_version").and_then(|v| v.as_u64())
                && ver != u64::from(SCHEMA_VERSION)
                && let Ok(found) = u32::try_from(ver)
            {
                return Err(SessionError::UnsupportedSchemaVersion { found });
            }
            Err(SessionError::InvalidHeader(err.to_string()))
        }
    }
}

pub(crate) fn decode_disk_message(content: &[u8]) -> Result<DiskMessage, String> {
    let text = std::str::from_utf8(content).map_err(|e| e.to_string())?;
    serde_json::from_str(text).map_err(|e| e.to_string())
}

fn parse_session_bytes(
    bytes: &[u8],
    expected_id: Option<&str>,
) -> Result<ParsedSession, SessionError> {
    let lines = split_jsonl_lines(bytes);
    let Some(header_line) = lines.first() else {
        return Err(SessionError::InvalidHeader(
            "empty session file".to_string(),
        ));
    };
    let header = parse_header_line(header_line.content, expected_id)?;
    let msg_lines = &lines[1..];
    let committed = header.committed_message_count;
    if msg_lines.len() < committed {
        return Err(SessionError::CommittedCountOutOfBounds {
            committed,
            actual: msg_lines.len(),
        });
    }

    let mut committed_messages = Vec::with_capacity(committed);
    for line in &msg_lines[..committed] {
        let disk =
            decode_disk_message(line.content).map_err(|reason| SessionError::InvalidMessage {
                line: line.line_number,
                reason,
            })?;
        disk.validate(line.line_number)?;
        committed_messages.push(disk.into_message());
    }

    let (committed_prefix_end, committed_ends_with_nl) = if committed == 0 {
        (header_line.raw_end, header_line.has_newline)
    } else {
        let last = &msg_lines[committed - 1];
        (last.raw_end, last.has_newline)
    };

    let mut tail_complete_lines = 0usize;
    let mut tail_has_corrupt_or_truncated = false;
    let mut first_tail_error = None;
    for line in &msg_lines[committed..] {
        let validation = decode_disk_message(line.content)
            .and_then(|disk| disk.validate(line.line_number).map_err(|e| e.to_string()));
        match validation {
            Ok(()) => tail_complete_lines += 1,
            Err(reason) => {
                tail_has_corrupt_or_truncated = true;
                if first_tail_error.is_none() {
                    first_tail_error = Some(SessionError::CorruptTail {
                        line: line.line_number,
                        reason,
                    });
                }
            }
        }
    }

    Ok(ParsedSession {
        header,
        committed_messages,
        committed_prefix_end,
        committed_ends_with_nl,
        tail_complete_lines,
        tail_has_corrupt_or_truncated,
        first_tail_error,
    })
}

pub(crate) fn parse_strict_bytes(
    bytes: &[u8],
    expected_id: Option<&str>,
) -> Result<Session, SessionError> {
    let parsed = parse_session_bytes(bytes, expected_id)?;
    if let Some(err) = parsed.first_tail_error {
        return Err(err);
    }
    Ok(Session::from_parts(
        parsed.header,
        parsed.committed_messages,
    ))
}

fn load_strict_path(path: &Path, expected_id: Option<&str>) -> Result<LoadOutcome, SessionError> {
    let bytes = read_session_bytes(path)?;
    let parsed = parse_session_bytes(&bytes, expected_id)?;
    if let Some(err) = parsed.first_tail_error {
        return Err(err);
    }
    let warnings = if parsed.tail_complete_lines > 0 {
        vec![LoadWarning::UncommittedTailIgnored {
            complete_lines: parsed.tail_complete_lines,
        }]
    } else {
        Vec::new()
    };
    Ok(LoadOutcome {
        session: Session::from_parts(parsed.header, parsed.committed_messages),
        warnings,
    })
}

fn stage_session_snapshot(
    session: &Session,
    expected_id: Option<&str>,
    now_unix: i64,
) -> Result<Vec<u8>, SessionError> {
    let mut header = session.to_header();
    header.updated_at = now_unix;
    header.committed_message_count = session.messages.len();
    header.validate(expected_id)?;

    let mut out =
        serde_json::to_vec(&header).map_err(|e| SessionError::InvalidHeader(e.to_string()))?;
    out.push(b'\n');

    for (idx, msg) in session.messages.iter().enumerate() {
        let line_num = 2 + idx;
        let disk = DiskMessage::from_message(msg, line_num)?;
        serde_json::to_writer(&mut out, &disk).map_err(|e| SessionError::InvalidMessage {
            line: line_num,
            reason: e.to_string(),
        })?;
        out.push(b'\n');
    }

    Ok(out)
}

fn validate_standalone_filename(path: &Path, err_path: &Path) -> Result<String, SessionError> {
    let raw_bytes = path.as_os_str().as_encoded_bytes();
    if matches!(raw_bytes.last(), Some(b'/' | b'\\')) {
        return Err(SessionError::InvalidDestination {
            path: err_path.to_path_buf(),
        });
    }
    let Some(os_name) = path.file_name() else {
        return Err(SessionError::InvalidDestination {
            path: err_path.to_path_buf(),
        });
    };
    let Some(name) = os_name.to_str() else {
        return Err(SessionError::InvalidDestination {
            path: err_path.to_path_buf(),
        });
    };
    if name.is_empty() || name == "." || name == ".." {
        return Err(SessionError::InvalidDestination {
            path: err_path.to_path_buf(),
        });
    }
    #[cfg(windows)]
    if name.ends_with('.') || name.ends_with(' ') || name.contains(':') {
        return Err(SessionError::InvalidDestination {
            path: err_path.to_path_buf(),
        });
    }
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".lock") {
        return Err(SessionError::InvalidDestination {
            path: err_path.to_path_buf(),
        });
    }
    if let Some(stem) = lower.strip_suffix(".jsonl")
        && validate_id(stem).is_ok()
    {
        return Err(SessionError::InvalidDestination {
            path: err_path.to_path_buf(),
        });
    }
    Ok(name.to_string())
}

fn is_regular_non_link_file(meta: &std::fs::Metadata) -> bool {
    let ft = meta.file_type();
    if ft.is_symlink() || !ft.is_file() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return false;
        }
    }
    true
}

/// Opens a child index, transcript, or lock without following a file alias.
pub(crate) fn open_private_regular(path: &Path, writable: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(writable).create(writable);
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
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !is_regular_non_link_file(&metadata) || !opened_file_has_one_link(&file, &metadata)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular file without links",
        ));
    }
    Ok(file)
}

#[cfg(unix)]
fn is_single_link_file(_path: &Path, meta: &std::fs::Metadata) -> io::Result<bool> {
    unix_file_has_one_link(meta)
}

#[cfg(unix)]
fn opened_file_has_one_link(_file: &File, meta: &std::fs::Metadata) -> io::Result<bool> {
    unix_file_has_one_link(meta)
}

#[cfg(unix)]
fn unix_file_has_one_link(meta: &std::fs::Metadata) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    Ok(meta.nlink() == 1)
}

#[cfg(windows)]
fn is_single_link_file(path: &Path, _meta: &std::fs::Metadata) -> io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    Ok(is_regular_non_link_file(&meta) && opened_file_has_one_link(&file, &meta)?)
}

#[cfg(windows)]
fn opened_file_has_one_link(file: &File, _meta: &std::fs::Metadata) -> io::Result<bool> {
    use std::ffi::c_void;
    use std::mem::{MaybeUninit, size_of};
    use std::os::windows::io::{AsRawHandle, RawHandle};

    const FILE_STANDARD_INFO_CLASS: i32 = 1;

    // Win32 FILE_STANDARD_INFO. BOOLEAN fields are single bytes.
    #[repr(C)]
    struct FileStandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        number_of_links: u32,
        delete_pending: u8,
        directory: u8,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: RawHandle,
            info_class: i32,
            info: *mut c_void,
            size: u32,
        ) -> i32;
    }

    let mut info = MaybeUninit::<FileStandardInfo>::uninit();
    // SAFETY: the handle remains open and the buffer matches the requested Win32 layout.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_STANDARD_INFO_CLASS,
            info.as_mut_ptr().cast(),
            size_of::<FileStandardInfo>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful query initialized the requested FILE_STANDARD_INFO.
    let info = unsafe { info.assume_init() };
    Ok(info.number_of_links == 1 && info.delete_pending == 0)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    // SAFETY: Both paths are live NUL-terminated strings for the duration of renameat2.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    // SAFETY: Both paths are live NUL-terminated strings for the duration of renameatx_np.
    let result = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }

    let from: Vec<_> = from.as_os_str().encode_wide().chain([0]).collect();
    let to: Vec<_> = to.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: Both paths are live NUL-terminated buffers. Zero flags disallow replacement.
    let result = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) };
    if result != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::hard_link(from, to)?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

fn resolve_and_check_standalone_target(path: &Path) -> Result<(PathBuf, String), SessionError> {
    let name = validate_standalone_filename(path, path)?;
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !is_regular_non_link_file(&meta)
                || !is_single_link_file(path, &meta).map_err(|source| SessionError::Io {
                    path: path.to_path_buf(),
                    source,
                })?
            {
                return Err(SessionError::InvalidDestination {
                    path: path.to_path_buf(),
                });
            }
            let canon = std::fs::canonicalize(path).map_err(|source| SessionError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            let actual_name = validate_standalone_filename(&canon, path)?;
            Ok((canon, actual_name))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let actual_parent = match std::fs::canonicalize(parent) {
                Ok(canon_parent) => canon_parent,
                Err(e) if e.kind() == io::ErrorKind::NotFound => std::path::absolute(parent)
                    .map_err(|source| SessionError::Io {
                        path: path.to_path_buf(),
                        source,
                    })?,
                Err(source) => {
                    return Err(SessionError::Io {
                        path: parent.to_path_buf(),
                        source,
                    });
                }
            };
            Ok((actual_parent.join(&name), name))
        }
        Err(source) => Err(SessionError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(label: &str) -> Self {
            let n = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "arbitrate-state-store-test-{label}-{}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn user_msg(content: &str) -> Message {
        Message {
            role: "user".to_string(),
            content: content.to_string(),
            ..Default::default()
        }
    }

    fn assistant_msg(content: &str) -> Message {
        Message {
            role: "assistant".to_string(),
            content: content.to_string(),
            ..Default::default()
        }
    }

    #[cfg(unix)]
    #[test]
    fn dropping_writer_releases_lock_with_another_descriptor_still_open() {
        let dir = TestTempDir::new("cloned-lock");
        let store = Store::at(dir.path.as_path()).unwrap();
        let session = Session::new_at("model", "", "", false, false, 1_768_991_445).unwrap();
        let id = session.id.clone();
        let writer = store.create(session).unwrap();

        // A child can temporarily inherit the open file description between fork and exec.
        // A duplicated file descriptor keeps that description alive deterministically.
        let inherited = writer._lock_file.0.try_clone().unwrap();
        assert!(matches!(
            store.open_for_resume(&id),
            Err(SessionError::Locked { .. })
        ));
        drop(writer);
        let resumed = store.open_for_resume(&id).unwrap();
        assert_eq!(resumed.writer.id(), id);
        drop(inherited);
    }

    #[test]
    fn save_atomic_failure_preserves_committed_generation_and_allows_retry() {
        let tmp = TestTempDir::new("save-atomic-fail");
        let store = Store::at(&tmp.path).expect("store");
        let sess = Session::new_at("deepseek-chat", "/repo", "sys", false, false, 1_768_991_445)
            .expect("session");
        let id = sess.id.clone();
        let mut writer = store.create(sess).expect("create");
        writer.append_message(user_msg("turn 1")).expect("append 1");
        writer.save_atomic_at(1_768_991_500).expect("commit turn 1");

        let jsonl_path = tmp.path.join(format!("{id}.jsonl"));
        let committed_bytes = std::fs::read(&jsonl_path).expect("read committed");

        writer.append_message(user_msg("turn 2")).expect("append 2");
        let after_append_bytes = std::fs::read(&jsonl_path).expect("read after append");

        let err = writer
            .save_atomic_at_with(1_768_991_600, |_path, _data| {
                Err(io::Error::other("injected atomic replace failure"))
            })
            .expect_err("injected failure must error");
        assert!(matches!(err, SessionError::Io { .. }));
        assert_eq!(
            std::fs::read(&jsonl_path).expect("disk unchanged"),
            after_append_bytes
        );
        assert_ne!(after_append_bytes, committed_bytes);
        assert_eq!(writer.session().updated_at, 1_768_991_500);
        assert_eq!(writer.session().committed_message_count, 1);

        writer
            .save_atomic_at(1_768_991_600)
            .expect("retry save_atomic_at succeeds");
        assert_eq!(writer.session().updated_at, 1_768_991_600);
        assert_eq!(writer.session().committed_message_count, 2);
        drop(writer);

        let loaded = store.load(&id).expect("load after retry");
        assert_eq!(loaded.session.updated_at, 1_768_991_600);
        assert_eq!(loaded.session.committed_message_count, 2);
        assert_eq!(loaded.session.messages.len(), 2);
    }

    #[test]
    fn save_to_failure_preserves_input_header_and_destination() {
        let tmp = TestTempDir::new("save-to-fail");
        let dest = tmp.path.join("nested").join("export.jsonl");

        let mut initial =
            Session::new_at("deepseek-chat", "/repo", "", false, false, 1_768_991_445)
                .expect("session");
        initial.messages.push(user_msg("initial"));
        save_to_at(&dest, &mut initial, 1_768_991_500).expect("initial save_to");
        let initial_bytes = std::fs::read(&dest).expect("read initial");

        let mut next = initial.clone();
        next.messages.push(assistant_msg("second"));
        assert_eq!(next.committed_message_count, 1);
        assert_eq!(next.updated_at, 1_768_991_500);

        let err = save_to_at_with(&dest, &mut next, 1_768_991_600, |_path, _data| {
            Err(io::Error::other("injected save_to failure"))
        })
        .expect_err("injected save_to failure must error");
        assert!(matches!(err, SessionError::Io { .. }));
        assert_eq!(
            std::fs::read(&dest).expect("destination preserved"),
            initial_bytes
        );
        assert_eq!(next.committed_message_count, 1);
        assert_eq!(next.updated_at, 1_768_991_500);

        save_to_at(&dest, &mut next, 1_768_991_600).expect("retry save_to succeeds");
        assert_eq!(next.committed_message_count, 2);
        assert_eq!(next.updated_at, 1_768_991_600);
        let loaded = load_from(&dest).expect("load_from");
        assert_eq!(loaded.session.messages.len(), 2);
    }

    #[test]
    fn partial_append_blocks_retry_until_atomic_rewrite() {
        let tmp = TestTempDir::new("partial-append");
        let store = Store::at(&tmp.path).expect("store");
        let sess = Session::new_at("deepseek-chat", "/repo", "", false, false, 1_768_991_445)
            .expect("session");
        let id = sess.id.clone();
        let mut writer = store.create(sess).expect("create");
        writer.append_message(user_msg("ok 1")).expect("append 1");
        writer.save_atomic_at(1_768_991_500).expect("commit 1");

        let err = writer
            .append_message_with(user_msg("partial message"), |file, bytes| {
                let half = bytes.len() / 2;
                file.write_all(&bytes[..half])?;
                file.flush()?;
                Err(io::Error::other("injected partial write error"))
            })
            .expect_err("partial append must fail");
        assert!(matches!(err, SessionError::Io { .. }));
        assert_eq!(writer.session().messages.len(), 1);

        let disk_after_partial = std::fs::read(writer.path()).expect("read partial file");
        let err2 = writer
            .append_message(user_msg("retry before rewrite"))
            .expect_err("subsequent append before rewrite must be blocked");
        assert!(matches!(err2, SessionError::AppendRecoveryRequired { .. }));
        assert_eq!(
            std::fs::read(writer.path()).expect("no bytes written"),
            disk_after_partial
        );

        writer
            .save_atomic_at(1_768_991_550)
            .expect("atomic rewrite clears recovery flag");
        writer
            .append_message(user_msg("retried message"))
            .expect("append allowed after atomic rewrite");
        writer.save_atomic_at(1_768_991_600).expect("commit retry");
        drop(writer);

        let loaded = store.load(&id).expect("load after recovery");
        assert!(loaded.warnings.is_empty());
        assert_eq!(loaded.session.messages.len(), 2);
        assert_eq!(loaded.session.messages[0].content, "ok 1");
        assert_eq!(loaded.session.messages[1].content, "retried message");
    }

    #[test]
    fn agent_end_prediction_is_persisted_by_second_atomic_save() {
        let tmp = TestTempDir::new("predicted-next");
        let store = Store::at(&tmp.path).expect("store");
        let sess = Session::new_at("deepseek-chat", "/repo", "", false, false, 1_768_991_445)
            .expect("session");
        let id = sess.id.clone();
        let mut writer = store.create(sess).expect("create");
        writer.append_message(user_msg("ask")).expect("append user");
        writer
            .append_message(assistant_msg("answer"))
            .expect("append assistant");
        writer.update_metadata(|m| {
            *m.turns = 1;
            *m.tool_calls = 2;
            m.usage.prompt_tokens = 10;
            m.usage.completion_tokens = 20;
            m.usage.total_tokens = 30;
            *m.cumulative_cost_usd = 0.05;
        });
        writer.save_atomic_at(1_768_991_500).expect("turn end save");

        let turn1_snapshot = std::fs::read(writer.path()).expect("read turn1 snapshot");
        assert!(writer.set_last_predicted_next("git status".to_string()));
        assert_eq!(
            std::fs::read(writer.path()).expect("disk unchanged before 2nd save"),
            turn1_snapshot
        );

        writer
            .save_atomic_at(1_768_991_505)
            .expect("agent end 2nd save");
        drop(writer);

        let loaded = store.load(&id).expect("load after 2nd save");
        assert_eq!(loaded.session.messages.len(), 2);
        assert_eq!(loaded.session.messages[1].predicted_next, "git status");
        assert_eq!(loaded.session.turns, 1);
        assert_eq!(loaded.session.tool_calls, 2);
        assert_eq!(loaded.session.usage.total_tokens, 30);
        assert!((loaded.session.cumulative_cost_usd - 0.05).abs() < 1e-12);
    }

    #[test]
    fn create_committed_at_failure_leaves_no_empty_jsonl_and_preserves_parent_and_lock() {
        let tmp = TestTempDir::new("create-committed-fail");
        let store = Store::at(&tmp.path).expect("store");

        let parent = Session::new_at("deepseek-chat", "/repo", "sys", false, false, 1_768_991_445)
            .expect("parent session");
        let parent_id = parent.id.clone();
        let mut parent_writer = store.create(parent).expect("create parent");
        parent_writer
            .append_message(user_msg("parent turn 1"))
            .expect("append parent");
        parent_writer
            .save_atomic_at(1_768_991_500)
            .expect("commit parent");
        let parent_snapshot = parent_writer.session().clone();
        drop(parent_writer);

        let parent_jsonl = tmp.path.join(format!("{parent_id}.jsonl"));
        let parent_bytes = std::fs::read(&parent_jsonl).expect("read parent bytes");

        let child = parent_snapshot.fork_at(1_768_991_600).expect("fork child");
        let child_id = child.id.clone();
        let child_jsonl = tmp.path.join(format!("{child_id}.jsonl"));
        let child_lock = tmp.path.join(format!("{child_id}.lock"));

        let err = store
            .create_committed_at_with(child, 1_768_991_610, |_path, _data| {
                Err(io::Error::other("injected disk failure"))
            })
            .expect_err("injected publish failure must return error");
        assert!(matches!(err, SessionError::Io { .. }), "got {err:?}");
        assert!(
            !child_jsonl.exists(),
            "failed create_committed_at must not leave .jsonl"
        );
        assert!(child_lock.exists(), "stable .lock file must be preserved");

        let relock = acquire_session_lock(&child_id, &child_lock, false)
            .expect("lock must be released after failure");
        drop(relock);

        let (infos, errs) = store.list().expect("list store");
        assert!(errs.is_empty(), "unexpected list errors: {errs:?}");
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].id, parent_id);
        assert_eq!(
            store.latest().expect("latest").expect("some").session.id,
            parent_id
        );
        assert_eq!(
            std::fs::read(&parent_jsonl).expect("parent bytes intact"),
            parent_bytes
        );
    }

    #[test]
    fn create_committed_at_rejects_invalid_message_without_touching_disk() {
        let tmp = TestTempDir::new("create-committed-invalid-msg");
        let sessions_dir = tmp.path.join("uncreated_sessions");
        let store = Store::at(&sessions_dir).unwrap();
        let mut child = Session::new("deepseek-chat", "/tmp/work", "", false, false).unwrap();
        child.messages.push(Message {
            role: String::new(), // invalid empty role
            content: "bad".into(),
            ..Message::default()
        });
        let err = store
            .create_committed_at(child, 1_768_991_620)
            .expect_err("invalid message must fail");
        assert!(
            matches!(err, SessionError::InvalidMessage { .. }),
            "{err:?}"
        );
        assert!(
            !sessions_dir.exists(),
            "invalid pre-populated message must fail in memory before creating dir or lock"
        );
    }
}
