//! Persistent conversation-to-project bindings (`~/.arbitrate/serve/bindings.json`).
//!
//! Strictly enforces `docs/m2-state-schema.md` §13 (`schema_version = 1`, `i64` UTC seconds)
//! and `D09`: missing files read as an empty store without creating directories, while
//! corrupt, empty, legacy-array, unsupported-version, or duplicate-key files return an
//! explicit [`BindingStoreError::Corrupt`] without overwriting disk state.

use crate::controlplane::frontend::ConvID;
use arbitrate_core::paths::Paths;
use arbitrate_state::atomic::{ensure_dir_0700, unix_now_secs, write_atomic_0600};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Current on-disk schema version for `bindings.json` (`docs/m2-state-schema.md` §13).
pub const BINDINGS_SCHEMA_VERSION: u32 = 1;

/// Clock injection hook returning UTC Unix seconds (`i64`).
pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

fn is_false(v: &bool) -> bool {
    !*v
}

/// One persisted conversation-to-project binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub conv_id: ConvID,
    #[serde(rename = "project_abs_path")]
    pub project_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub yolo: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BindingsFile {
    // Deliberately no `#[serde(default)]`: missing `schema_version` must fail loud (D09).
    schema_version: u32,
    bindings: Vec<Binding>,
}

/// Errors produced by [`BindingStore`].
#[derive(Debug)]
pub enum BindingStoreError {
    NotFound(ConvID),
    InvalidInput(String),
    ResolvePaths(String),
    Corrupt { path: PathBuf, detail: String },
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for BindingStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(conv) => write!(f, "controlplane: binding not found: {conv}"),
            Self::InvalidInput(msg) => write!(f, "controlplane: {msg}"),
            Self::ResolvePaths(msg) => write!(f, "controlplane: resolve serve dir: {msg}"),
            Self::Corrupt { path, detail } => {
                write!(
                    f,
                    "controlplane: corrupt bindings {}: {detail}",
                    path.display()
                )
            }
            Self::Io { path, source } => {
                write!(f, "controlplane: bindings {} I/O: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for BindingStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// In-process synchronized JSON store for conversation bindings.
pub struct BindingStore {
    path: PathBuf,
    clock: ClockFn,
    mu: Mutex<()>,
}

impl BindingStore {
    /// Resolves `~/.arbitrate/serve/bindings.json` (honoring `SEEK_HOME`).
    ///
    /// Lazily initialized: neither the parent directory nor the file is created on open.
    pub fn open() -> Result<Self, BindingStoreError> {
        let paths = Paths::resolve().map_err(|e| BindingStoreError::ResolvePaths(e.to_string()))?;
        Ok(Self::open_at(paths.serve_bindings()))
    }

    /// Opens a store at an explicit path (test/custom injection seam).
    pub fn open_at(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            clock: Arc::new(unix_now_secs),
            mu: Mutex::new(()),
        }
    }

    /// Replaces the UTC timestamp clock used by [`BindingStore::put`].
    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }

    /// Returns the resolved on-disk file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the binding for `conv`, or [`BindingStoreError::NotFound`].
    pub fn get(&self, conv: &ConvID) -> Result<Binding, BindingStoreError> {
        let _guard = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        let all = self.load_locked()?;
        all.get(conv)
            .cloned()
            .ok_or_else(|| BindingStoreError::NotFound(conv.clone()))
    }

    /// Returns all bindings sorted lexicographically by `conv_id`.
    ///
    /// A missing file returns an empty `Vec` without touching disk.
    pub fn list(&self) -> Result<Vec<Binding>, BindingStoreError> {
        let _guard = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        let all = self.load_locked()?;
        Ok(all.into_values().collect())
    }

    /// Upserts `binding`, stamps `updated_at` with UTC Unix seconds, and atomically writes disk.
    pub fn put(&self, mut binding: Binding) -> Result<(), BindingStoreError> {
        if binding.project_path.is_empty() {
            return Err(BindingStoreError::InvalidInput(format!(
                "Put with empty project path (conv {})",
                binding.conv_id
            )));
        }
        let _guard = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.load_locked()?;
        binding.updated_at = (self.clock)();
        all.insert(binding.conv_id.clone(), binding);
        self.save_locked(&all)
    }

    /// Deletes the binding for `conv`, returning [`BindingStoreError::NotFound`] if absent.
    pub fn delete(&self, conv: &ConvID) -> Result<(), BindingStoreError> {
        let _guard = self.mu.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.load_locked()?;
        if all.remove(conv).is_none() {
            return Err(BindingStoreError::NotFound(conv.clone()));
        }
        self.save_locked(&all)
    }

    fn load_locked(&self) -> Result<BTreeMap<ConvID, Binding>, BindingStoreError> {
        let bytes = match std::fs::read(&self.path) {
            Ok(data) => data,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(source) => {
                return Err(BindingStoreError::Io {
                    path: self.path.clone(),
                    source,
                });
            }
        };

        let parsed: BindingsFile =
            serde_json::from_slice(&bytes).map_err(|err| BindingStoreError::Corrupt {
                path: self.path.clone(),
                detail: err.to_string(),
            })?;

        if parsed.schema_version != BINDINGS_SCHEMA_VERSION {
            return Err(BindingStoreError::Corrupt {
                path: self.path.clone(),
                detail: format!(
                    "unsupported schema_version {} (expected {BINDINGS_SCHEMA_VERSION})",
                    parsed.schema_version
                ),
            });
        }

        let mut by_conv = BTreeMap::new();
        for binding in parsed.bindings {
            if binding.project_path.is_empty() {
                return Err(BindingStoreError::Corrupt {
                    path: self.path.clone(),
                    detail: format!("binding {} has empty project_abs_path", binding.conv_id),
                });
            }
            if by_conv.insert(binding.conv_id.clone(), binding).is_some() {
                return Err(BindingStoreError::Corrupt {
                    path: self.path.clone(),
                    detail: "duplicate conv_id in bindings.json".to_owned(),
                });
            }
        }
        Ok(by_conv)
    }

    fn save_locked(&self, all: &BTreeMap<ConvID, Binding>) -> Result<(), BindingStoreError> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_dir_0700(parent).map_err(|source| BindingStoreError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let payload = BindingsFile {
            schema_version: BINDINGS_SCHEMA_VERSION,
            bindings: all.values().cloned().collect(),
        };
        let mut bytes =
            serde_json::to_vec_pretty(&payload).map_err(|err| BindingStoreError::Corrupt {
                path: self.path.clone(),
                detail: format!("encode bindings: {err}"),
            })?;
        bytes.push(b'\n');
        write_atomic_0600(&self.path, &bytes).map_err(|source| BindingStoreError::Io {
            path: self.path.clone(),
            source,
        })
    }
}
