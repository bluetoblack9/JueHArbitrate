//! macOS Seatbelt (`/usr/bin/sandbox-exec`) subprocess confinement.

use std::fs;
use std::path::{Path, PathBuf};

use super::{Capabilities, Options, SandboxError};

const SANDBOX_EXEC_PATH: &str = "/usr/bin/sandbox-exec";

pub(super) fn capabilities() -> Capabilities {
    let ok = Path::new(SANDBOX_EXEC_PATH).is_file();
    Capabilities {
        fs_write: ok,
        network_deny: ok,
    }
}

pub(super) fn argv(
    opt: &Options,
    program: &str,
    args: &[String],
) -> Result<(String, Vec<String>), SandboxError> {
    if !capabilities().fs_write {
        return Err(SandboxError::PlatformUnsupported);
    }
    let profile = profile_for(opt)?;
    let mut out = Vec::with_capacity(args.len() + 4);
    out.push("-p".to_string());
    out.push(profile);
    out.push("--".to_string());
    out.push(program.to_string());
    out.extend(args.iter().cloned());
    Ok((SANDBOX_EXEC_PATH.to_string(), out))
}

pub(super) fn run_trampoline_if_requested() {}

pub(super) fn profile_for(opt: &Options) -> Result<String, SandboxError> {
    let mut b = String::new();
    b.push_str("(version 1)\n");
    b.push_str("(allow default)\n");
    b.push_str("(deny file-write*)\n");

    let mut dirs: Vec<String> = Vec::with_capacity(opt.writable_dirs.len() + 2);
    if let Some(tmp) = std::env::temp_dir().to_str()
        && !tmp.is_empty()
    {
        dirs.push(tmp.to_string());
    }
    dirs.push("/private/tmp".to_string());
    dirs.extend(opt.writable_dirs.iter().cloned());

    b.push_str("(allow file-write*");
    for d in dirs {
        validate_sbpl_path(&d)?;
        let resolved = resolve_realpath(&d)?;
        validate_sbpl_path(&resolved)?;
        let trimmed = strip_trailing_slash(&resolved);
        if !trimmed.is_empty() {
            b.push_str("\n  (subpath \"");
            b.push_str(&escape_sbpl(trimmed));
            b.push_str("\")");
        }
    }
    b.push_str("\n  (literal \"/dev/null\")");
    b.push_str(")\n");

    if !opt.allow_network {
        b.push_str("(deny network*)\n");
    }
    Ok(b)
}

fn validate_sbpl_path(s: &str) -> Result<(), SandboxError> {
    if s.chars().any(|c| (c as u32) < 0x20 || c == '\x7F') {
        return Err(SandboxError::InvalidOption(
            "writable_dirs path contains forbidden control character".into(),
        ));
    }
    Ok(())
}

fn resolve_realpath(raw: &str) -> Result<String, SandboxError> {
    let path = PathBuf::from(raw);
    let abs = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map_err(|e| SandboxError::PlatformFailed(format!("current_dir: {e}")))?
            .join(path)
    };
    let final_path = fs::canonicalize(&abs).unwrap_or(abs);
    final_path
        .to_str()
        .map(str::to_string)
        .ok_or_else(|| SandboxError::InvalidOption("writable_dirs path is not valid UTF-8".into()))
}

fn strip_trailing_slash(s: &str) -> &str {
    if s == "/" {
        return s;
    }
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() && s.starts_with('/') {
        "/"
    } else {
        trimmed
    }
}

fn escape_sbpl(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}
