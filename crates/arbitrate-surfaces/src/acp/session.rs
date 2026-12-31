//! Working-directory dual-anchoring for ACP `session/new`.
//!
//! Headless ACP clients may spawn `arbitrate acp` from a daemon directory and
//! deliver the actual project root only in `session/new`'s `cwd` parameter.
//! [`anchor_session`] aligns both process cwd (`std::env::set_current_dir`) and
//! the permission policy ([`Reanchorer`]) together, rolling back the process
//! directory if policy re-anchoring fails.

use arbitrate_core::paths::{canonical_project_root, project_id};
use arbitrate_tools::permission::Policy;
use std::path::{Path, PathBuf};

/// Subset of [`Policy`] required to re-anchor tool path authorization.
pub trait Reanchorer: Send + Sync {
    fn reanchor(&self, cwd: &Path) -> Result<(), String>;
}

impl Reanchorer for Policy {
    fn reanchor(&self, cwd: &Path) -> Result<(), String> {
        Policy::reanchor(self, cwd).map_err(|err| err.to_string())
    }
}

/// Resolved per-session working directory and project identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    /// Canonical absolute project root the session runs in.
    pub abs: PathBuf,
    /// 16-hex project identifier under `~/.arbitrate/projects/`.
    pub project_id: String,
    /// Human-facing project basename used as the ACP `sessionId`.
    pub name: String,
}

/// Validates and canonicalizes `cwd`, updates the process working directory, and
/// optionally re-anchors `reanchorer`.
///
/// An empty `cwd` keeps the current process directory (Zed-compatible no-op).
/// Non-existent or non-directory targets fail loudly with the offending path in
/// the error message. If `reanchorer` fails after `set_current_dir`, the process
/// working directory is restored best-effort.
pub fn anchor_session(cwd: &str, reanchorer: Option<&dyn Reanchorer>) -> Result<Anchor, String> {
    let prev_cwd = std::env::current_dir().ok();
    let target = if cwd.is_empty() {
        std::env::current_dir().map_err(|err| format!("acp: resolve session cwd \"\": {err}"))?
    } else {
        let raw = Path::new(cwd);
        if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|err| format!("acp: resolve session cwd {cwd:?}: {err}"))?
                .join(raw)
        }
    };

    let abs = canonical_project_root(&target)
        .map_err(|err| format!("acp: session cwd {}: {err}", target.display()))?;
    if !abs.is_dir() {
        return Err(format!(
            "acp: session cwd {}: not a directory",
            target.display()
        ));
    }

    std::env::set_current_dir(&abs)
        .map_err(|err| format!("acp: session cwd {}: {err}", abs.display()))?;

    if let Some(policy) = reanchorer
        && let Err(err) = policy.reanchor(&abs)
    {
        if let Some(prev) = prev_cwd {
            let _ = std::env::set_current_dir(&prev);
        }
        return Err(format!("acp: reanchor policy to {}: {err}", abs.display()));
    }

    let id = project_id(&abs);
    let name = abs
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| abs.display().to_string());

    Ok(Anchor {
        abs,
        project_id: id,
        name,
    })
}
