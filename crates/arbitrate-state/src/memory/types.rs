use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};

use super::SCHEMA_VERSION;
use crate::fs_atomic::atomic_write_bytes;

#[derive(Debug)]
pub enum MemoryError {
    NotFound(String),
    EmptyName,
    InvalidSchemaVersion {
        path: PathBuf,
        line: Option<usize>,
        found: u32,
    },
    MissingSchemaVersion {
        path: PathBuf,
        line: Option<usize>,
    },
    CorruptJson {
        path: PathBuf,
        line: Option<usize>,
        detail: String,
    },
    EmptyEntryName {
        path: PathBuf,
        line: usize,
    },
    RecoveryRequired {
        path: PathBuf,
    },
    LineTooLong {
        path: PathBuf,
        line: usize,
        limit: usize,
    },
    Io {
        path: PathBuf,
        source: io::Error,
    },
}

impl MemoryError {
    pub(super) fn io(path: &Path, source: io::Error) -> Self {
        Self::Io {
            path: path.to_owned(),
            source,
        }
    }

    pub(super) fn corrupt(path: &Path, line: Option<usize>, detail: impl Into<String>) -> Self {
        Self::CorruptJson {
            path: path.to_owned(),
            line,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn location(f: &mut fmt::Formatter<'_>, path: &Path, line: Option<usize>) -> fmt::Result {
            write!(f, "{}", path.display())?;
            if let Some(line) = line {
                write!(f, ":{line}")?;
            }
            Ok(())
        }

        match self {
            Self::NotFound(name) => write!(f, "memory entry {name:?} not found"),
            Self::EmptyName => f.write_str("memory entry name is required"),
            Self::InvalidSchemaVersion { path, line, found } => {
                location(f, path, *line)?;
                write!(f, ": unsupported schema version {found}")
            }
            Self::MissingSchemaVersion { path, line } => {
                location(f, path, *line)?;
                f.write_str(": missing schema_version")
            }
            Self::CorruptJson { path, line, detail } => {
                location(f, path, *line)?;
                write!(f, ": corrupt JSON: {detail}")
            }
            Self::EmptyEntryName { path, line } => {
                location(f, path, Some(*line))?;
                f.write_str(": memory entry name is empty")
            }
            Self::RecoveryRequired { path } => {
                write!(f, "{}: memory archive recovery is required", path.display())
            }
            Self::LineTooLong { path, line, limit } => {
                location(f, path, Some(*line))?;
                write!(f, ": JSONL record exceeds {limit} bytes")
            }
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

impl std::error::Error for MemoryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub project_id: String,
    pub abs_path: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub schema_version: u32,
    pub name: String,
    pub tagline: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub auto_sourced: bool,
    #[serde(default)]
    pub observe_count: u64,
    #[serde(default)]
    pub recall_count: u64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub last_recalled_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_reason: Option<String>,
}

impl Entry {
    pub fn new(
        name: impl Into<String>,
        tagline: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            name: name.into(),
            tagline: tagline.into(),
            content: content.into(),
            tags: Vec::new(),
            pinned: false,
            auto_sourced: false,
            observe_count: 0,
            recall_count: 0,
            created_at: 0,
            updated_at: 0,
            last_recalled_at: 0,
            stale_since: None,
            archived_at: None,
            archive_reason: None,
        }
    }

    pub fn is_stale(&self) -> bool {
        self.stale_since.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub name: String,
    pub tagline: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserveStats {
    pub schema_version: u32,
    #[serde(default)]
    pub sessions_observed: u64,
    #[serde(default)]
    pub candidates_seen: u64,
    #[serde(default)]
    pub candidates_saved: u64,
    pub updated_at: i64,
}

#[derive(Deserialize)]
struct VersionHeader {
    #[serde(default, deserialize_with = "present_version")]
    schema_version: Option<u32>,
}

fn present_version<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u32>, D::Error> {
    u32::deserialize(deserializer).map(Some)
}

pub(super) fn decode_json<T: DeserializeOwned>(
    path: &Path,
    line: Option<usize>,
    bytes: &[u8],
) -> Result<T, MemoryError> {
    let invalid = |error: serde_json::Error| MemoryError::corrupt(path, line, error.to_string());
    if !is_json_object(bytes) {
        return Err(MemoryError::corrupt(path, line, "expected a JSON object"));
    }
    let header: VersionHeader = serde_json::from_slice(bytes).map_err(invalid)?;
    match header.schema_version {
        Some(SCHEMA_VERSION) => serde_json::from_slice(bytes).map_err(invalid),
        Some(found) => Err(MemoryError::InvalidSchemaVersion {
            path: path.to_owned(),
            line,
            found,
        }),
        None => Err(MemoryError::MissingSchemaVersion {
            path: path.to_owned(),
            line,
        }),
    }
}

pub(super) fn is_json_object(bytes: &[u8]) -> bool {
    bytes.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'{')
}

pub(super) fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>, MemoryError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(MemoryError::io(path, source)),
    }
}

pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, MemoryError> {
    read_optional_bytes(path)?
        .map(|data| decode_json(path, None, &data))
        .transpose()
}

pub(super) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), MemoryError> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| MemoryError::corrupt(path, None, error.to_string()))?;
    bytes.push(b'\n');
    atomic_write_bytes(path, &bytes, true).map_err(|source| MemoryError::io(path, source))
}
