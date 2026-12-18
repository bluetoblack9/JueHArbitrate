use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use arbitrate_tools::cancel::CancelSignal;
use tempfile::NamedTempFile;

use super::UpgradeError;

pub(super) fn resolve_exe_path() -> Result<PathBuf, UpgradeError> {
    std::env::current_exe()
        .map(canonical_or_original)
        .map_err(|err| UpgradeError::Other(format!("locate current executable: {err}")))
}

fn canonical_or_original(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

pub(super) fn permission(error: io::Error, operation: &str, path: &Path) -> UpgradeError {
    let detail = format!("{operation} {}: {error}", path.display());
    if error.kind() != io::ErrorKind::PermissionDenied {
        return UpgradeError::Other(detail);
    }
    #[cfg(windows)]
    let hint = "Re-run from a PowerShell launched as Administrator";
    #[cfg(not(windows))]
    let hint = "Try: sudo arbitrate -upgrade";
    UpgradeError::PermissionDenied(format!("{detail}. {hint}"))
}

pub(super) fn install(
    candidate: NamedTempFile,
    target: &Path,
    cancel: &CancelSignal,
) -> Result<(), UpgradeError> {
    // Convert into a path guard to close the candidate handle before renames.
    let mut candidate = candidate.into_temp_path();
    #[cfg(windows)]
    let _guard = windows::lock();
    if cancel.is_cancelled() {
        return Err(UpgradeError::Cancelled);
    }

    #[cfg(not(windows))]
    let result =
        fs::rename(&candidate, target).map_err(|err| permission(err, "replace executable", target));
    #[cfg(windows)]
    let result = replace_with_backup(
        &candidate,
        target,
        |from, to| fs::rename(from, to),
        |path| fs::remove_file(path),
    );
    result?;
    // The candidate path is no longer ours after rename.
    candidate.disable_cleanup(true);
    Ok(())
}

#[cfg(any(windows, test))]
fn backup_path(target: &Path) -> PathBuf {
    let mut backup = target.as_os_str().to_owned();
    backup.push(".old");
    PathBuf::from(backup)
}

#[cfg(any(windows, test))]
fn remove_backup_if_target_exists(
    target: &Path,
    backup: &Path,
    remove: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), UpgradeError> {
    let metadata =
        fs::metadata(target).map_err(|err| permission(err, "inspect executable", target))?;
    if !metadata.is_file() {
        return Err(UpgradeError::Other(format!(
            "executable is not a file: {}",
            target.display()
        )));
    }
    match remove(backup) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(permission(err, "remove stale upgrade backup", backup)),
    }
}

#[cfg(any(windows, test))]
fn replace_with_backup(
    candidate: &Path,
    target: &Path,
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
    remove: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), UpgradeError> {
    let backup = backup_path(target);
    remove_backup_if_target_exists(target, &backup, remove)?;

    rename(target, &backup).map_err(|err| permission(err, "back up executable", target))?;
    if let Err(error) = rename(candidate, target) {
        let install_error = permission(error, "install executable", target);
        if let Err(error) = rename(&backup, target) {
            let rollback = permission(error, "rollback failed. Recover original from", &backup);
            return Err(match (install_error, rollback) {
                (
                    UpgradeError::PermissionDenied(install),
                    UpgradeError::PermissionDenied(rollback) | UpgradeError::Other(rollback),
                )
                | (UpgradeError::Other(install), UpgradeError::PermissionDenied(rollback)) => {
                    UpgradeError::PermissionDenied(format!("{install}. {rollback}"))
                }
                (install, rollback) => UpgradeError::Other(format!("{install}. {rollback}")),
            });
        }
        return Err(install_error);
    }
    Ok(())
}

pub(super) fn cleanup_stale_old() {
    #[cfg(windows)]
    {
        let _guard = windows::lock();
        if let Ok(target) = resolve_exe_path() {
            let _ = remove_backup_if_target_exists(&target, &backup_path(&target), |path| {
                fs::remove_file(path)
            });
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::sync::{Mutex, MutexGuard, PoisonError};

    static REPLACE: Mutex<()> = Mutex::new(());

    pub(super) fn lock() -> MutexGuard<'static, ()> {
        REPLACE.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
