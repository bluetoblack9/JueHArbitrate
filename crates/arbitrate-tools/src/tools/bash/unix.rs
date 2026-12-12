use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::bgjob::{ProcessTree, SpawnError, SpawnSpec};
use crate::registry::ToolError;

use super::{Shell, ShellArgv};

pub(super) fn argv(shell: Shell, command: &str) -> Result<ShellArgv, ToolError> {
    if shell != Shell::Native {
        return Err(ToolError::Execution(
            "bash: PowerShell is unavailable on this platform".into(),
        ));
    }
    Ok(ShellArgv {
        program: "/bin/bash".into(),
        args: vec!["-c".into(), command.into()],
    })
}

pub(super) fn executable(dir: &Path, name: &str) -> Option<PathBuf> {
    let path = dir.join(name);
    let metadata = path.metadata().ok()?;
    (metadata.is_file() && metadata.permissions().mode() & 0o111 != 0).then_some(path)
}

pub(super) fn spawn(
    spec: &SpawnSpec,
    authorize: impl FnOnce() -> Result<(), SpawnError>,
) -> Result<ProcessTree, SpawnError> {
    ProcessTree::spawn_guarded(spec, authorize)
}
