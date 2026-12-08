//! O(1) stat-only blind-write observation store with handle-bound file identity.
//!
//! Tracks files read during a session so whole-file overwrites (`write`) refuse
//! unread (`Unseen`), externally modified (`Stale`), or elided (`Elided`) files.
//!
//! Platform identity guarantees:
//! - Unix: `(dev, ino)` from `MetadataExt`, detecting same-size same-mtime rename-overs
//!   both via open `File` handles and via `Metadata`.
//! - Windows: `(dwVolumeSerialNumber, nFileIndex)` via `GetFileInformationByHandle`
//!   when reading from an open `File` handle (`Token::from_file`, `Store::observe`,
//!   `Store::plan`, `Decision::matches_file`), detecting same-size same-mtime NTFS
//!   rename-overs; metadata-only fallback (`Token::from_metadata` / `Decision::matches`)
//!   or FAT volumes degrade to `(size, mtime)`.

use std::collections::HashMap;
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use crate::permission::FileIdentity;

/// Verdict for a proposed whole-file overwrite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Unseen,
    Stale,
    Elided,
}

/// O(1) freshness fingerprint: file identity `(dev, ino)` plus `(size, modified)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl Token {
    /// Captures a handle-bound [`Token`] from an open [`File`].
    pub fn from_file(file: &File) -> io::Result<Self> {
        let id = FileIdentity::from_file(file)?;
        Ok(Self::from_identity(id))
    }

    /// Captures a [`Token`] from [`Metadata`].
    ///
    /// On Unix this includes `(dev, ino)`. On Windows/other without a file handle,
    /// `(dev, ino)` is `(0, 0)` and degrades to `(size, modified)`.
    pub fn from_metadata(meta: &Metadata) -> Self {
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let (dev, ino) = (0u64, 0u64);

        Self {
            dev,
            ino,
            size: meta.len(),
            modified: meta.modified().ok(),
        }
    }

    /// Converts a [`FileIdentity`] captured during permission-verified reads into a [`Token`].
    pub fn from_identity(id: FileIdentity) -> Self {
        Self {
            dev: id.dev,
            ino: id.ino,
            size: id.size,
            modified: id.modified,
        }
    }

    /// Returns `true` iff both tokens represent the same file version.
    ///
    /// Fails closed (`false`) whenever either side has `modified == None`.
    pub fn matches(&self, other: &Self) -> bool {
        let (Some(a), Some(b)) = (self.modified, other.modified) else {
            return false;
        };
        self.dev == other.dev && self.ino == other.ino && self.size == other.size && a == b
    }

    fn matches_metadata_fallback(&self, other: &Self) -> bool {
        let (Some(a), Some(b)) = (self.modified, other.modified) else {
            return false;
        };
        if self.size != other.size || a != b {
            return false;
        }
        #[cfg(unix)]
        {
            self.dev == other.dev && self.ino == other.ino
        }
        #[cfg(not(unix))]
        {
            if (self.dev != 0 || self.ino != 0) && (other.dev != 0 || other.ino != 0) {
                self.dev == other.dev && self.ino == other.ino
            } else {
                true
            }
        }
    }
}

/// Actionable plan returned by [`Store::plan`] for a proposed whole-file write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub status: Status,
    pub guarded: bool,
    pub exists: bool,
    pub token: Option<Token>,
}

impl Decision {
    /// Verifies that an open [`File`] still matches the planned token (handle-bound).
    pub fn matches_file(&self, file: &File) -> bool {
        let Some(expected) = self.token else {
            return false;
        };
        let Ok(current) = Token::from_file(file) else {
            return false;
        };
        expected.matches(&current)
    }

    /// Verifies that [`Metadata`] still matches the planned token.
    pub fn matches(&self, meta: &Metadata) -> bool {
        let Some(expected) = self.token else {
            return false;
        };
        let current = Token::from_metadata(meta);
        expected.matches_metadata_fallback(&current)
    }
}

#[derive(Debug, Default)]
struct StoreInner {
    seen: HashMap<PathBuf, Token>,
    elided: HashMap<PathBuf, Token>,
}

/// Thread-safe per-session file observation store.
#[derive(Debug, Default)]
pub struct Store {
    inner: Mutex<StoreInner>,
}

impl Store {
    /// Creates an empty per-session [`Store`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a complete observation using a handle-bound [`Token`] captured from the read fd.
    pub fn observe_token(&self, path: impl AsRef<Path>, token: Token) {
        let key = path.as_ref().to_path_buf();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.seen.insert(key.clone(), token);
        guard.elided.remove(&key);
    }

    /// Records an elided observation using a handle-bound [`Token`].
    ///
    /// Never downgrades an existing complete observation in `seen`.
    pub fn note_elided_token(&self, path: impl AsRef<Path>, token: Token) {
        let key = path.as_ref().to_path_buf();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.seen.contains_key(&key) {
            guard.elided.insert(key, token);
        }
    }

    /// Convenience path-based observation (silently ignored if missing or unreadable).
    pub fn observe(&self, path: impl AsRef<Path>) {
        if let Some(tok) = token_for_path(path.as_ref()) {
            self.observe_token(path, tok);
        }
    }

    /// Convenience path-based elided note (silently ignored if missing or unreadable).
    pub fn note_elided(&self, path: impl AsRef<Path>) {
        if let Some(tok) = token_for_path(path.as_ref()) {
            self.note_elided_token(path, tok);
        }
    }

    /// Drops all observations (complete and elided) for `path`.
    pub fn forget(&self, path: impl AsRef<Path>) {
        let key = path.as_ref();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.seen.remove(key);
        guard.elided.remove(key);
    }

    /// Plans how a whole-file write to `path` must proceed.
    pub fn plan(&self, path: impl AsRef<Path>) -> Decision {
        let path = path.as_ref();
        let Ok(meta) = fs::metadata(path) else {
            return Decision {
                status: Status::Ok,
                guarded: true,
                exists: false,
                token: None,
            };
        };
        if !meta.is_file() {
            return Decision {
                status: Status::Ok,
                guarded: false,
                exists: false,
                token: None,
            };
        }
        let cur = token_for_existing_regular(path, &meta);

        let (prev, eprev) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                guard.seen.get(path).copied(),
                guard.elided.get(path).copied(),
            )
        };

        if let Some(prev_tok) = prev {
            if prev_tok.matches(&cur) {
                Decision {
                    status: Status::Ok,
                    guarded: true,
                    exists: true,
                    token: Some(prev_tok),
                }
            } else {
                Decision {
                    status: Status::Stale,
                    guarded: true,
                    exists: true,
                    token: None,
                }
            }
        } else if let Some(elided_tok) = eprev {
            if !elided_tok.matches(&cur) {
                // Stale outranks Elided.
                Decision {
                    status: Status::Stale,
                    guarded: true,
                    exists: true,
                    token: None,
                }
            } else {
                Decision {
                    status: Status::Elided,
                    guarded: true,
                    exists: true,
                    token: None,
                }
            }
        } else {
            Decision {
                status: Status::Unseen,
                guarded: true,
                exists: true,
                token: None,
            }
        }
    }

    /// Convenience wrapper returning only [`Decision::status`].
    pub fn check(&self, path: impl AsRef<Path>) -> Status {
        self.plan(path).status
    }

    /// Optional-store helper: `None` yields an unguarded `Status::Ok` decision.
    pub fn plan_opt(store: Option<&Store>, path: impl AsRef<Path>) -> Decision {
        match store {
            Some(s) => s.plan(path),
            None => Decision {
                status: Status::Ok,
                guarded: false,
                exists: false,
                token: None,
            },
        }
    }

    /// Optional-store helper: `None` yields `Status::Ok`.
    pub fn check_opt(store: Option<&Store>, path: impl AsRef<Path>) -> Status {
        Self::plan_opt(store, path).status
    }
}

fn token_for_path(path: &Path) -> Option<Token> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some(token_for_existing_regular(path, &meta))
}

fn token_for_existing_regular(path: &Path, meta: &Metadata) -> Token {
    #[cfg(windows)]
    {
        if let Ok(file) = File::open(path)
            && let Ok(tok) = Token::from_file(&file)
        {
            return tok;
        }
        Token::from_metadata(meta)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Token::from_metadata(meta)
    }
}

/// Renders the model-facing refusal message naming the recovery step, or `""` for `Status::Ok`.
pub fn explain(status: Status, path: impl AsRef<Path>) -> String {
    let p = path.as_ref().display();
    match status {
        Status::Unseen => format!(
            "write refused: {p} already exists and has not been read in this session. \
             `write` replaces the WHOLE file, so writing now would discard content you have never seen. \
             Call `read` on it first (then write, or use `edit` if you only need to change part of it)."
        ),
        Status::Stale => format!(
            "write refused: {p} changed on disk after you read it — another process, \
             a build step, or a git operation touched it. Overwriting now would silently discard \
             those changes. Call `read` on it again to see the current contents, then decide."
        ),
        Status::Elided => format!(
            "write refused: {p} is too large to show in one read — parts of it were elided, \
             so you have not seen every byte and `write` would replace them blind. Re-reading will not help \
             (the same parts get elided again). Use `edit` for changes you can state precisely; for a full \
             rewrite of a file this size, ask the user first."
        ),
        Status::Ok => String::new(),
    }
}
