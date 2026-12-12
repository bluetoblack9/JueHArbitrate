//! Network-free skill source fetcher traits injected by upper layers.

use std::fmt;
use std::path::PathBuf;

/// Error returned by an injected skill archive or git repository fetcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchError {
    message: String,
}

impl FetchError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

/// Synchronous archive download boundary so `arbitrate-state` remains network-free.
pub trait TarballFetcher: Send + Sync {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError>;
}

/// Request to fetch a git-backed skill source into a staging directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitFetchRequest {
    pub url: String,
    pub subpath: Option<String>,
    pub dest_dir: PathBuf,
}

/// Resolved git checkout metadata returned by [`GitFetcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitFetchResult {
    pub checkout_dir: PathBuf,
    pub resolved_commit: String,
}

/// Synchronous git fetch boundary injected by upper layers or tests.
pub trait GitFetcher: Send + Sync {
    fn fetch_repo(&self, request: &GitFetchRequest) -> Result<GitFetchResult, FetchError>;
}

use std::fs::Metadata;
use std::io;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::skill::{SkillSet, is_valid_skill_name};

mod archive;
mod binding;
mod create;
mod draft;
#[cfg(unix)]
mod held_dir;
mod manage;
mod stage;

pub use binding::{PreparedInstallTarget, prepare_install_target};
pub use create::{create, write_project_skill};
pub use draft::DraftStore;
pub use manage::{install, resolve_install_target, uninstall, update, update_all};
pub use stage::StageStore;

pub const STAGING_DIR_PREFIX: &str = "arbitrate-skill-staging-";
pub const MAX_PACKAGE_FILES: usize = 200;
pub const MAX_ARCHIVE_ENTRIES: usize = 1024;
pub const MAX_ARCHIVE_EXTRACTED_BYTES: u64 = 32 * 1024 * 1024;
pub const BODY_PREVIEW_CHARS: usize = 500;
pub const DRAFTS_DIR_NAME: &str = ".drafts";
pub const DRAFT_SIDECAR_NAME: &str = ".distill.json";
pub const DRAFT_STATUS_REVIEWABLE: &str = "reviewable";
pub const DRAFT_STATUS_WEAK: &str = "weak";
pub const DRAFT_STATUS_NO_SIDECAR: &str = "(no sidecar)";
pub const DEFAULT_DRAFT_TTL_SECS: i64 = 14 * 86_400;
pub const DEFAULT_MAX_DRAFTS: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SourceType {
    #[default]
    Auto,
    Local,
    Git,
    Https,
}

#[derive(Debug)]
pub enum SkillMgrError {
    InvalidInput(String),
    InvalidName(String),
    NameMismatch {
        expected: String,
        actual: String,
    },
    AlreadyExists(PathBuf),
    NotFound(String),
    BuiltinProtected(String),
    MissingSidecar(PathBuf),
    InvalidSidecar {
        path: PathBuf,
        detail: String,
    },
    InvalidSkill(String),
    Fetch(FetchError),
    ChecksumMismatch {
        expected: String,
        actual: String,
    },
    UnsafeArchivePath(String),
    ArchiveLimitExceeded(String),
    UnsupportedArchive(String),
    UnknownStageId(String),
    StageBusy(String),
    TargetChanged(PathBuf),
    EffectInterrupted,
    ReservedMetadata(PathBuf),
    RecoveryRequired(PathBuf),
    PublishRollback {
        publish: io::Error,
        rollback: io::Error,
        backup: PathBuf,
    },
    StageDigestMismatch {
        stage_id: String,
    },
    Io {
        path: Option<PathBuf>,
        source: io::Error,
    },
}

pub struct StageOptions {
    pub source: String,
    pub source_type: SourceType,
    pub name: Option<String>,
    pub subpath: Option<String>,
    /// 仅当用户显式固定 `--sha256` 时设置；未固定时为 `None`（保障后续 `update` 可拉取新版归档）
    pub sha256: Option<String>,
    pub tarball_fetcher: Option<Arc<dyn TarballFetcher>>,
    pub git_fetcher: Option<Arc<dyn GitFetcher>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagePreview {
    pub stage_id: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub source_type: SourceType,
    pub subpath: Option<String>,
    pub sha256: Option<String>,
    pub resolved_commit: Option<String>,
    pub files: Vec<String>,
    pub body_preview: String,
    pub content_digest: String,
}

#[derive(Debug, Clone, Default)]
pub struct CommitOptions {
    pub expected_name: Option<String>,
    pub expected_source: Option<String>,
    pub expected_content_digest: Option<String>,
    pub project: bool,
    pub project_dir: Option<PathBuf>,
    pub user_dir: Option<PathBuf>,
    pub force: bool,
    pub now: Option<i64>,
    pub preserve_installed_at: Option<i64>,
}

pub struct InstallOptions {
    pub stage: StageOptions,
    pub project: bool,
    pub project_dir: Option<PathBuf>,
    pub user_dir: Option<PathBuf>,
    pub force: bool,
    pub now: Option<i64>,
    pub preserve_installed_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallResult {
    pub name: String,
    pub dir: PathBuf,
    pub source_type: SourceType,
    pub warnings: Vec<String>,
}

pub struct UninstallOptions<'a> {
    pub name: String,
    pub user_dir: Option<PathBuf>,
    pub builtins: Option<&'a SkillSet>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallResult {
    pub name: String,
    pub path: PathBuf,
}

pub struct UpdateOptions {
    pub name: String,
    pub user_dir: Option<PathBuf>,
    pub tarball_fetcher: Option<Arc<dyn TarballFetcher>>,
    pub git_fetcher: Option<Arc<dyn GitFetcher>>,
    pub now: Option<i64>,
}

pub struct UpdateAllOptions {
    pub user_dir: Option<PathBuf>,
    pub tarball_fetcher: Option<Arc<dyn TarballFetcher>>,
    pub git_fetcher: Option<Arc<dyn GitFetcher>>,
    pub now: Option<i64>,
}

#[derive(Debug)]
pub struct UpdateResult {
    pub name: String,
    pub path: Option<PathBuf>,
    pub error: Option<SkillMgrError>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CreateOptions {
    pub name: String,
    pub description: String,
    pub into: Option<PathBuf>,
    pub project: bool,
    pub project_dir: Option<PathBuf>,
    pub user_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateResult {
    pub name: String,
    pub dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct WriteProjectOptions {
    pub project_dir: Option<PathBuf>,
    pub name: String,
    pub md: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftSource {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    #[serde(default)]
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterTraceEntry {
    pub stage: String,
    pub verdict: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DraftGenerator {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt_rev: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftSidecar {
    pub schema_version: u32,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub recurrence: u64,
    #[serde(default)]
    pub suggested_scope: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<DraftSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filter_trace: Vec<FilterTraceEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator: Option<DraftGenerator>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftInfo {
    pub name: String,
    pub status: String,
    pub recurrence: u64,
    pub suggested_scope: String,
    pub created_at: i64,
    pub dir: PathBuf,
    pub sources: Vec<DraftSource>,
    pub filter_trace: Vec<FilterTraceEntry>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftDetail {
    pub info: DraftInfo,
    pub md: Vec<u8>,
    pub side: Option<DraftSidecar>,
}

impl SourceType {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Local => "local",
            Self::Git => "git",
            Self::Https => "https",
        }
    }
}

impl fmt::Display for SkillMgrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => f.write_str(message),
            Self::InvalidName(name) => write!(f, "invalid skill name {name:?}"),
            Self::NameMismatch { expected, actual } => {
                write!(f, "expected skill {expected:?}, got {actual:?}")
            }
            Self::AlreadyExists(path) => write!(f, "skill already exists at {}", path.display()),
            Self::NotFound(name) => write!(f, "skill {name:?} not found"),
            Self::BuiltinProtected(name) => write!(f, "built-in skill {name:?} cannot be removed"),
            Self::MissingSidecar(path) => write!(f, "missing install record at {}", path.display()),
            Self::InvalidSidecar { path, detail } => {
                write!(f, "invalid sidecar {}: {detail}", path.display())
            }
            Self::InvalidSkill(detail) => write!(f, "invalid skill: {detail}"),
            Self::Fetch(err) => write!(f, "skill fetch: {err}"),
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "skill archive SHA-256 mismatch: expected {expected}, got {actual}"
            ),
            Self::UnsafeArchivePath(path) => write!(f, "unsafe skill archive path {path:?}"),
            Self::ArchiveLimitExceeded(detail) => {
                write!(f, "skill archive exceeds limit: {detail}")
            }
            Self::UnsupportedArchive(source) => write!(f, "unsupported skill archive {source:?}"),
            Self::UnknownStageId(id) => write!(f, "unknown staged skill {id:?}"),
            Self::StageBusy(id) => write!(f, "staged skill {id:?} is being committed"),
            Self::TargetChanged(path) => {
                write!(f, "skill installation target changed: {}", path.display())
            }
            Self::EffectInterrupted => {
                f.write_str("skill installation was interrupted before publication")
            }
            Self::ReservedMetadata(path) => write!(
                f,
                "source package contains reserved metadata {}",
                path.display()
            ),
            Self::RecoveryRequired(path) => write!(
                f,
                "skill installation recovery required at {}",
                path.display()
            ),
            Self::PublishRollback {
                publish,
                rollback,
                backup,
            } => write!(
                f,
                "skill publication failed: {publish}; rollback failed: {rollback}; backup at {}",
                backup.display()
            ),
            Self::StageDigestMismatch { stage_id } => {
                write!(f, "staged skill {stage_id:?} changed after preview")
            }
            Self::Io {
                path: Some(path),
                source,
            } => write!(f, "{}: {source}", path.display()),
            Self::Io { path: None, source } => source.fmt(f),
        }
    }
}

impl std::error::Error for SkillMgrError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Fetch(err) => Some(err),
            Self::PublishRollback { publish, .. } => Some(publish),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for SkillMgrError {
    fn from(source: io::Error) -> Self {
        Self::Io { path: None, source }
    }
}

impl From<FetchError> for SkillMgrError {
    fn from(source: FetchError) -> Self {
        Self::Fetch(source)
    }
}

fn io_at(path: &Path, source: io::Error) -> SkillMgrError {
    SkillMgrError::Io {
        path: Some(path.to_owned()),
        source,
    }
}

fn require_skill_name(name: &str) -> Result<(), SkillMgrError> {
    if !is_valid_skill_name(name) {
        return Err(SkillMgrError::InvalidName(name.to_owned()));
    }
    Ok(())
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink()
            || meta.file_attributes() & crate::assets::FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

pub fn detect_source_type(source: &str) -> SourceType {
    let source = source.trim();
    if (source.starts_with("git@") && source.contains(':'))
        || ["git://", "ssh://", "file://"]
            .iter()
            .any(|prefix| source.starts_with(prefix))
    {
        return SourceType::Git;
    }
    if source.starts_with("https://") || source.starts_with("http://") {
        let url_path = source
            .split(['?', '#'])
            .next()
            .unwrap_or(source)
            .to_ascii_lowercase();
        return if [".tar.gz", ".tgz", ".tar", ".zip"]
            .iter()
            .any(|extension| url_path.ends_with(extension))
        {
            SourceType::Https
        } else {
            SourceType::Git
        };
    }
    SourceType::Local
}

pub fn split_ref_fragment(source: &str) -> (&str, Option<&str>) {
    match source.split_once('#') {
        Some((url, fragment)) if !fragment.is_empty() => (url, Some(fragment)),
        Some((url, _)) => (url, None),
        None => (source, None),
    }
}
