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
