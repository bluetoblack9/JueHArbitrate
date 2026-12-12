use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use arbitrate_core::childenv;
use tokio::process::Command;

use crate::mcpconfig::ServerEntry;

use super::{Client, Error, ErrorKind, Limits};

impl Client {
    /// Launch an explicit executable with the supplied physical working directory.
    /// The caller snapshots host PATH directories before processing server entries.
    pub fn start_server(
        entry: &ServerEntry,
        cwd: &Path,
        path_dirs: &[PathBuf],
        limits: Limits,
    ) -> Result<Self, Error> {
        let program = resolve(&entry.command, cwd, path_dirs)?;
        let mut command = Command::new(program);
        command
            .args(&entry.args)
            .current_dir(cwd)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let env = childenv::sanitized(&[]);
        command.envs(env.iter().filter_map(|item| item.split_once('=')));
        command.envs(&entry.env);
        let mut child = command
            .spawn()
            .map_err(|error| start_error(error.to_string()))?;
        let stdin = child.stdin.take().expect("spawn configured piped stdin");
        let stdout = child.stdout.take().expect("spawn configured piped stdout");
        Ok(Self::attach(stdout, stdin, Some(child), limits))
    }
}

fn start_error(detail: impl Into<String>) -> Error {
    Error::new("start server", ErrorKind::Transport(detail.into()))
}

fn resolve(command: &str, cwd: &Path, path_dirs: &[PathBuf]) -> Result<PathBuf, Error> {
    let program = Path::new(command);
    if !cwd.is_absolute() || command.trim().is_empty() {
        return Err(start_error(
            "expected a command and an absolute working directory",
        ));
    }
    #[cfg(windows)]
    {
        use std::path::Component;
        if !program.is_absolute()
            && (program.has_root()
                || matches!(program.components().next(), Some(Component::Prefix(_))))
        {
            return Err(start_error(
                "drive-relative and root-relative Windows commands are ambiguous",
            ));
        }
        if is_batch(program) {
            return Err(start_error("Windows batch files require an implicit shell"));
        }
    }

    if program.is_absolute() || program.file_name() != Some(program.as_os_str()) {
        let candidate = cwd.join(program);
        return executable(&candidate).ok_or_else(|| {
            start_error(format!(
                "command is not an executable: {}",
                candidate.display()
            ))
        });
    }
    path_dirs
        .iter()
        .filter(|directory| directory.is_absolute())
        .find_map(|directory| executable(&directory.join(program)))
        .ok_or_else(|| {
            start_error(format!(
                "command {command:?} was not found in absolute host PATH directories"
            ))
        })
}

#[cfg(windows)]
fn is_batch(path: &Path) -> bool {
    path.extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("bat") || extension.eq_ignore_ascii_case("cmd")
        })
}

fn executable(path: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let with_extension;
    #[cfg(windows)]
    let path = if path.extension().is_none() && !path.is_file() {
        with_extension = path.with_extension("exe");
        with_extension.as_path()
    } else {
        path
    };
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    let full = fs::canonicalize(path).ok()?;
    #[cfg(windows)]
    if is_batch(&full) {
        return None;
    }
    Some(full)
}
