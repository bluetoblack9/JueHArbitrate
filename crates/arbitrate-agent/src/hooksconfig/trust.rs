use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use arbitrate_core::paths::{Paths, canonical_project_root};
use arbitrate_state::atomic;
use serde::{Deserialize, Serialize};

use super::private::{ensure_parent, open_private};

const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Hooks,
    Mcp,
}

impl Scope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hooks => "hooks",
            Self::Mcp => "mcp",
        }
    }

    fn key(self, project: &str) -> String {
        format!("{}:{project}", self.as_str())
    }
}

/// One approval tied to exactly one resource domain and physical project path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustRecord {
    pub scope: Scope,
    pub project_path: String,
    pub sha256: String,
    pub approved_at: i64,
}

#[derive(Clone, Debug)]
pub struct TrustListing {
    pub entries: Vec<TrustRecord>,
    pub warning: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustData {
    schema_version: u32,
    entries: BTreeMap<String, TrustRecord>,
}

impl Default for TrustData {
    fn default() -> Self {
        Self {
            schema_version: VERSION,
            entries: BTreeMap::new(),
        }
    }
}

/// Reads current approvals on demand. Changes re-read under a stable, exclusive
/// lock before atomically replacing the trust store.
#[derive(Clone, Debug)]
pub struct TrustStore {
    path: PathBuf,
}

impl TrustStore {
    pub fn new(paths: &Paths) -> Self {
        Self {
            path: paths.trusted_projects_json(),
        }
    }

    pub fn list(&self) -> TrustListing {
        let (data, warning) = self.snapshot();
        TrustListing {
            entries: data.entries.into_values().collect(),
            warning,
        }
    }

    pub fn is_trusted(&self, scope: Scope, project: &Path, digest: &str) -> io::Result<bool> {
        let canonical = canonical_project_root(project)?;
        Ok(self.matches_canonical(scope, &canonical, digest).0)
    }

    pub fn approve(&self, scope: Scope, project: &Path, digest: &str, time: i64) -> io::Result<()> {
        let canonical = canonical_project_root(project)?;
        self.approve_canonical(scope, &canonical, digest, time)
    }

    pub fn reset(&self, scope: Scope, project: &Path) -> io::Result<bool> {
        let canonical = canonical_project_root(project)?;
        let key = scope.key(project_text(&canonical)?);
        self.update(|data| data.entries.remove(&key).is_some())
    }

    pub fn reset_all(&self) -> io::Result<bool> {
        self.update(|data| {
            let had_entries = !data.entries.is_empty();
            data.entries.clear();
            had_entries
        })
    }

    pub(super) fn matches_canonical(
        &self,
        scope: Scope,
        project: &Path,
        digest: &str,
    ) -> (bool, Option<String>) {
        let (data, warning) = self.snapshot();
        let project = match project_text(project) {
            Ok(project) => project,
            Err(err) => return (false, Some(err.to_string())),
        };
        let matches = data
            .entries
            .get(&scope.key(project))
            .is_some_and(|entry| entry.sha256 == digest);
        (matches, warning)
    }

    pub(super) fn approve_canonical(
        &self,
        scope: Scope,
        project: &Path,
        digest: &str,
        time: i64,
    ) -> io::Result<()> {
        if !valid_digest(digest) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected lowercase SHA-256",
            ));
        }
        let project = project_text(project)?;
        self.update(|data| {
            data.entries.insert(
                scope.key(project),
                TrustRecord {
                    scope,
                    project_path: project.into(),
                    sha256: digest.into(),
                    approved_at: time,
                },
            );
            true
        })?;
        Ok(())
    }

    fn snapshot(&self) -> (TrustData, Option<String>) {
        match self.read() {
            Ok(data) => (data, None),
            Err(err) => (
                TrustData::default(),
                Some(format!("trust store {}: {err}", self.path.display())),
            ),
        }
    }

    fn read(&self) -> io::Result<TrustData> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(TrustData::default()),
            Err(err) => return Err(err),
        };
        let data: TrustData =
            serde_json::from_slice(&bytes).map_err(|err| invalid_data(err.to_string()))?;
        if data.schema_version != VERSION {
            return Err(invalid_data(format!(
                "unsupported version {}",
                data.schema_version
            )));
        }
        if data.entries.iter().any(|(key, entry)| {
            key != &entry.scope.key(&entry.project_path)
                || !Path::new(&entry.project_path).is_absolute()
                || !valid_digest(&entry.sha256)
        }) {
            return Err(invalid_data("invalid project approval"));
        }
        Ok(data)
    }

    fn update(&self, change: impl FnOnce(&mut TrustData) -> bool) -> io::Result<bool> {
        let lock_path = self.path.with_extension("lock");
        ensure_parent(&lock_path)?;
        let lock = open_private(&lock_path)?;
        lock.lock()?;
        // A malformed trust file may be replaced by an explicit approval or
        // reset. An OS read failure is returned so it cannot erase approvals.
        let (mut data, repair) = match self.read() {
            Ok(data) => (data, false),
            Err(err) if err.kind() == io::ErrorKind::InvalidData => (TrustData::default(), true),
            Err(err) => return Err(err),
        };
        if change(&mut data) || repair {
            let mut bytes = serde_json::to_vec(&data)?;
            bytes.push(b'\n');
            atomic::write_atomic_0600(&self.path, &bytes)?;
            return Ok(true);
        }
        Ok(false)
    }
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn project_text(project: &Path) -> io::Result<&str> {
    project
        .to_str()
        .ok_or_else(|| invalid_data("project path is not valid Unicode"))
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
