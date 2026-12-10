//! Fallback no-op sandbox implementation for Windows and other platforms.

use super::{Capabilities, Options, SandboxError};

pub(super) fn capabilities() -> Capabilities {
    Capabilities {
        fs_write: false,
        network_deny: false,
    }
}

pub(super) fn argv(
    _opt: &Options,
    program: &str,
    args: &[String],
) -> Result<(String, Vec<String>), SandboxError> {
    Ok((program.to_string(), args.to_vec()))
}

pub(super) fn run_trampoline_if_requested() {}
