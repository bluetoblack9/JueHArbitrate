//! Opt-in `cron/env` dotenv-style overlay parsing and cross-platform deduplicating merge.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;

use super::RoutineError;

fn read_overlay(path: &Path) -> io::Result<String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    // This runs during child admission on the host runtime. A FIFO must
    // never wait for a writer. Keep accepting links to regular files.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    let mut raw = String::new();
    file.read_to_string(&mut raw)?;
    Ok(raw)
}

/// Parses a minimal `KEY=VALUE` env overlay file. Returns `Ok(None)` when the file does not exist.
pub fn load_env_file(path: &Path) -> Result<Option<BTreeMap<String, String>>, RoutineError> {
    let raw = match read_overlay(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(RoutineError::Env(format!(
                "routines: read env file {}: {err}",
                path.display()
            )));
        }
    };

    let mut out = BTreeMap::new();
    for (idx, raw_line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((before, after)) = line.split_once('=') else {
            return Err(RoutineError::Env(format!(
                "routines: env file {}:{line_no} missing '='",
                path.display()
            )));
        };
        let key = before.trim();
        if key.is_empty() {
            return Err(RoutineError::Env(format!(
                "routines: env file {}:{line_no} empty key",
                path.display()
            )));
        }
        let val = strip_balanced_quotes(after);
        out.insert(key.to_owned(), val.to_owned());
    }

    Ok(Some(out))
}

fn strip_balanced_quotes(val: &str) -> &str {
    let bytes = val.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return &val[1..val.len() - 1];
        }
    }
    val
}

/// Merges `base` with `overlay`, filtering colliding keys (`exact` on Unix, ASCII case-insensitive
/// on Windows) and appending `overlay` entries in deterministic `BTreeMap` order.
pub fn merge_env(
    base: &[(String, String)],
    overlay: Option<&BTreeMap<String, String>>,
) -> Vec<(String, String)> {
    merge_env_with_case_folding(base, overlay, cfg!(windows))
}

/// Cross-platform testable helper allowing explicit case-folding selection on any host OS.
pub fn merge_env_with_case_folding(
    base: &[(String, String)],
    overlay: Option<&BTreeMap<String, String>>,
    case_insensitive: bool,
) -> Vec<(String, String)> {
    let Some(overlay) = overlay.filter(|m| !m.is_empty()) else {
        return base.to_vec();
    };

    let mut out = Vec::with_capacity(base.len() + overlay.len());
    for (k, v) in base {
        let collides = if case_insensitive {
            overlay.keys().any(|ok| ok.eq_ignore_ascii_case(k))
        } else {
            overlay.contains_key(k)
        };
        if !collides {
            out.push((k.clone(), v.clone()));
        }
    }

    if case_insensitive {
        let mut deduped: Vec<(String, String)> = Vec::with_capacity(overlay.len());
        for (k, v) in overlay {
            deduped.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
            deduped.push((k.clone(), v.clone()));
        }
        out.extend(deduped);
    } else {
        for (k, v) in overlay {
            out.push((k.clone(), v.clone()));
        }
    }

    out
}
