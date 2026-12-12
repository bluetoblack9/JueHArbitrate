use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use base64::{Engine, engine::general_purpose::STANDARD};

use crate::bgjob::{ProcessTree, SpawnError, SpawnSpec};
use crate::registry::ToolError;

use super::{Shell, ShellArgv};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
}

fn system_directory() -> Result<PathBuf, ToolError> {
    let mut buffer = vec![0u16; 32_768];
    // SAFETY: buffer is writable UTF-16 storage for the specified count.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(ToolError::Execution(
            "bash: cannot resolve the Windows system directory".into(),
        ));
    }
    let path = PathBuf::from(OsString::from_wide(&buffer[..length]));
    if !path.is_absolute() {
        return Err(ToolError::Execution(
            "bash: Windows system directory is not absolute".into(),
        ));
    }
    Ok(path)
}

pub(super) fn argv(shell: Shell, command: &str) -> Result<ShellArgv, ToolError> {
    let directory = system_directory()?;
    match shell {
        Shell::Native => Ok(ShellArgv {
            program: directory.join("cmd.exe"),
            args: Vec::new(),
            // /S strips the first and last quotes around the command operand.
            // Pass the inner command text unchanged, including any quotes.
            raw_tail: Some(format!("/D /S /C \"{command}\"")),
        }),
        Shell::PowerShell => Ok(ShellArgv {
            program: directory.join(r"WindowsPowerShell\v1.0\powershell.exe"),
            // PowerShell decodes UTF-16LE before parsing the script so quotes
            // in the script never pass through Windows argv parsing.
            args: [
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-EncodedCommand",
            ]
            .into_iter()
            .map(str::to_owned)
            .chain(std::iter::once(
                STANDARD.encode(
                    command
                        .encode_utf16()
                        .flat_map(u16::to_le_bytes)
                        .collect::<Vec<_>>(),
                ),
            ))
            .collect(),
            raw_tail: None,
        }),
    }
}

pub(super) fn executable(dir: &Path, name: &str) -> Option<PathBuf> {
    let path = dir.join(name);
    let extensions = ["exe", "com", "bat", "cmd"];
    match path.extension().and_then(|extension| extension.to_str()) {
        Some(ext)
            if extensions
                .iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed)) =>
        {
            path.is_file().then_some(path)
        }
        Some(_) => None,
        None => extensions
            .iter()
            .map(|ext| path.with_extension(ext))
            .find(|file| file.is_file()),
    }
}

pub(super) fn spawn(
    spec: &SpawnSpec,
    raw_tail: Option<&str>,
    authorize: impl FnOnce() -> Result<(), SpawnError>,
) -> Result<ProcessTree, SpawnError> {
    ProcessTree::spawn_guarded(spec, raw_tail, authorize)
}
