//! Dual-axis (count + age) garbage collection for `runs/*.jsonl` and `triggers/.malformed/*.json`.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::RoutineError;

pub const DEFAULT_RUNS_KEEP_RECENT: usize = 100;
pub const DEFAULT_RUNS_MAX_AGE_SECS: i64 = 30 * 86_400;
pub const DEFAULT_MALFORMED_KEEP_RECENT: usize = 20;
pub const DEFAULT_MALFORMED_MAX_AGE_SECS: i64 = 14 * 86_400;

/// Explicit retention axis setting eliminating `0` / `-1` magic-number ambiguity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RetentionAxis<T> {
    #[default]
    Default,
    Disabled,
    Limit(T),
}

/// Options controlling one GC sweep.
#[derive(Debug, Clone, Default)]
pub struct GcOptions {
    pub keep_recent: RetentionAxis<usize>,
    pub max_age_secs: RetentionAxis<i64>,
    pub now: Option<SystemTime>,
}

/// Result of one best-effort GC sweep.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GcReport {
    pub removed: usize,
    pub errors: Vec<String>,
}

struct GcEntry {
    name: String,
    path: PathBuf,
    mtime: SystemTime,
}

/// Sweeps old `runs/<run_id>.jsonl` files while never touching `<job>.lock` or non-regular entries.
pub fn gc_runs(runs_dir: &Path, opts: GcOptions) -> Result<GcReport, RoutineError> {
    if runs_dir.as_os_str().is_empty() {
        return Err(RoutineError::Other(
            "routines: gc_runs: dir required".into(),
        ));
    }
    gc_by_age_and_count(
        runs_dir,
        ".jsonl",
        opts,
        DEFAULT_RUNS_KEEP_RECENT,
        DEFAULT_RUNS_MAX_AGE_SECS,
    )
}

/// Sweeps old `triggers/.malformed/<id>.json` files.
pub fn gc_malformed_triggers(
    malformed_dir: &Path,
    opts: GcOptions,
) -> Result<GcReport, RoutineError> {
    if malformed_dir.as_os_str().is_empty() {
        return Err(RoutineError::Other(
            "routines: gc_malformed_triggers: dir required".into(),
        ));
    }
    gc_by_age_and_count(
        malformed_dir,
        ".json",
        opts,
        DEFAULT_MALFORMED_KEEP_RECENT,
        DEFAULT_MALFORMED_MAX_AGE_SECS,
    )
}

fn gc_by_age_and_count(
    dir: &Path,
    suffix: &str,
    opts: GcOptions,
    default_keep: usize,
    default_age_secs: i64,
) -> Result<GcReport, RoutineError> {
    let keep_recent = match opts.keep_recent {
        RetentionAxis::Default => Some(default_keep),
        RetentionAxis::Disabled => None,
        RetentionAxis::Limit(n) => Some(n),
    };
    let max_age_secs = match opts.max_age_secs {
        RetentionAxis::Default => Some(default_age_secs),
        RetentionAxis::Disabled => None,
        RetentionAxis::Limit(s) if s >= 0 => Some(s),
        RetentionAxis::Limit(s) => {
            return Err(RoutineError::Other(format!(
                "routines: gc max_age_secs must be >= 0 (use RetentionAxis::Disabled to disable), got {s}"
            )));
        }
    };

    if keep_recent.is_none() && max_age_secs.is_none() {
        return Ok(GcReport::default());
    }

    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(GcReport::default()),
        Err(err) => return Err(RoutineError::Io(err)),
    };

    let mut filtered = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(suffix) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        filtered.push(GcEntry {
            name,
            path: entry.path(),
            mtime,
        });
    }

    if filtered.is_empty() {
        return Ok(GcReport::default());
    }

    filtered.sort_by(|a, b| b.mtime.cmp(&a.mtime).then_with(|| b.name.cmp(&a.name)));

    let now = opts.now.unwrap_or_else(SystemTime::now);
    let cutoff = max_age_secs
        .and_then(|s| u64::try_from(s).ok())
        .and_then(|s| now.checked_sub(Duration::from_secs(s)));

    let mut report = GcReport::default();
    for (idx, item) in filtered.iter().enumerate() {
        let over_count = keep_recent.is_some_and(|k| idx >= k);
        let too_old = cutoff.is_some_and(|c| item.mtime < c);
        if !over_count && !too_old {
            continue;
        }
        match std::fs::remove_file(&item.path) {
            Ok(()) => report.removed += 1,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => report
                .errors
                .push(format!("remove {}: {err}", item.path.display())),
        }
    }

    Ok(report)
}
