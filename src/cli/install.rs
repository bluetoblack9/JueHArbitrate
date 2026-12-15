//! Explicit PATH installation.

use arbitrate_core::pathop::{self, PathopError, WindowsBackend};

#[cfg(not(windows))]
pub(super) fn run_install() -> Result<&'static str, String> {
    Err("install: adding arbitrate to PATH is only supported on Windows".into())
}

#[cfg(windows)]
pub(super) fn run_install() -> Result<&'static str, String> {
    let exe = std::env::current_exe().map_err(|error| format!("install: locate self: {error}"))?;
    let parent = exe
        .parent()
        .ok_or_else(|| "install: executable has no parent directory".to_owned())?;
    let canonical = arbitrate_core::paths::canonical_project_root(parent)
        .map_err(|error| format!("install: resolve executable directory: {error}"))?;
    let dir = canonical
        .to_str()
        .ok_or_else(|| "install: executable directory contains non-Unicode text".to_owned())?;
    let in_user = pathop::is_in_user_path(dir);
    let in_process = pathop::is_in_path(dir);
    install(in_user, in_process, || {
        pathop::ensure_in_path_with_broadcast(dir)
    })
}

/// Run the explicit installation flow against an injected Windows PATH backend.
pub fn run_install_with(
    dir: &str,
    backend: &mut dyn WindowsBackend,
) -> Result<&'static str, String> {
    let in_user = pathop::is_in_user_path_windows(dir, backend);
    let in_process = backend
        .abs(dir)
        .ok()
        .zip(
            backend
                .process_path()
                .and_then(|path| path.into_string().ok()),
        )
        .is_some_and(|(dir, path)| {
            path.split(';')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .any(|entry| pathop::clean_windows(entry).eq_ignore_ascii_case(&dir))
        });
    install(in_user, in_process, || {
        pathop::ensure_in_path_windows(dir, true, backend)
    })
}

fn install(
    in_user: Result<bool, PathopError>,
    in_process: bool,
    add: impl FnOnce() -> Result<bool, PathopError>,
) -> Result<&'static str, String> {
    const USER_PATH: &str = "arbitrate is already in your user PATH. Restart your terminal for the change to take effect.";
    let in_user = in_user.map_err(|error| format!("install: read user PATH: {error}"))?;
    if in_process {
        return Ok("arbitrate is already in PATH");
    }
    if in_user {
        return Ok(USER_PATH);
    }
    if add().map_err(|error| format!("install: {error}"))? {
        Ok("arbitrate added to PATH. Restart your terminal for the change to take effect.")
    } else {
        Ok(USER_PATH)
    }
}
