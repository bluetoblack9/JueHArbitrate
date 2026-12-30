//! External JSON trigger inbox (`triggers/<id>.json`) processing and pure-`std` RFC 3339 parsing.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::cancel::CancelSignal;

use super::RoutineError;
use super::job::{Job, NotifyPolicy, Status};
use super::notify::{
    Notifier, SpeakerDispatcher, WebhookDispatcher, dispatch_terminal_notifications,
};
use super::run::{RunRecorder, new_run_id};
use super::schedule::Schedule;
use super::subprocess::SubprocessFn;
use super::tick::{ExecOutcome, execute_process_tree, format_command_argv};

/// Minimum age in seconds before a trigger file is consumed (half-written file defense).
pub const TRIGGER_MTIME_QUIET_SECS: u64 = 1;

/// External trigger file schema (`triggers/<id>.json`; public contract without `schema_version`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trigger {
    #[serde(default)]
    pub trigger_id: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    #[serde(default)]
    pub ttl_minutes: u64,
}

/// Pure-`std` RFC 3339 parser supporting `YYYY-MM-DD[T|t| ]HH:MM:SS[.fraction](Z|z|+HH:MM|-HH:MM)`
/// with calendar/leap-year validation, returning UTC Unix seconds.
pub fn parse_rfc3339_to_unix_secs(s: &str) -> Result<i64, String> {
    let bytes = s.as_bytes();
    if bytes.len() < 20 {
        return Err(format!("invalid RFC 3339 timestamp {s:?}: too short"));
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(format!("invalid RFC 3339 timestamp {s:?}: bad separators"));
    }

    let year = parse_digits_u32(&bytes[0..4])
        .ok_or_else(|| format!("invalid RFC 3339 year in {s:?}"))? as i64;
    let month =
        parse_digits_u32(&bytes[5..7]).ok_or_else(|| format!("invalid RFC 3339 month in {s:?}"))?;
    let day =
        parse_digits_u32(&bytes[8..10]).ok_or_else(|| format!("invalid RFC 3339 day in {s:?}"))?;
    let hour = parse_digits_u32(&bytes[11..13])
        .ok_or_else(|| format!("invalid RFC 3339 hour in {s:?}"))?;
    let minute = parse_digits_u32(&bytes[14..16])
        .ok_or_else(|| format!("invalid RFC 3339 minute in {s:?}"))?;
    let second = parse_digits_u32(&bytes[17..19])
        .ok_or_else(|| format!("invalid RFC 3339 second in {s:?}"))?;

    if !(1..=12).contains(&month) {
        return Err(format!("invalid RFC 3339 month {month} in {s:?}"));
    }
    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return Err(format!(
            "invalid RFC 3339 day {day} for {year:04}-{month:02}"
        ));
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(format!("invalid RFC 3339 time-of-day in {s:?}"));
    }

    let mut pos = 19;
    if pos < bytes.len() && bytes[pos] == b'.' {
        pos += 1;
        let frac_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == frac_start {
            return Err(format!(
                "invalid RFC 3339 empty fractional seconds in {s:?}"
            ));
        }
    }

    let tail = &bytes[pos..];
    let offset_secs: i128 = match tail {
        [b'Z'] | [b'z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let oh = parse_digits_u32(&[*h1, *h2])
                .ok_or_else(|| format!("invalid RFC 3339 offset hour in {s:?}"))?;
            let om = parse_digits_u32(&[*m1, *m2])
                .ok_or_else(|| format!("invalid RFC 3339 offset minute in {s:?}"))?;
            if oh > 23 || om > 59 {
                return Err(format!("RFC 3339 offset out of range in {s:?}"));
            }
            let mag = i128::from(oh) * 3_600 + i128::from(om) * 60;
            if *sign == b'+' { mag } else { -mag }
        }
        _ => {
            return Err(format!("invalid RFC 3339 timezone offset in {s:?}"));
        }
    };

    let days = days_from_civil(year, month, day);
    let total_secs =
        days * 86_400 + i128::from(hour) * 3_600 + i128::from(minute) * 60 + i128::from(second)
            - offset_secs;
    i64::try_from(total_secs).map_err(|_| format!("RFC 3339 timestamp out of i64 range: {s:?}"))
}

fn parse_digits_u32(slice: &[u8]) -> Option<u32> {
    if slice.is_empty() {
        return None;
    }
    let mut val = 0u32;
    for &b in slice {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(val)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days algorithm (inverse of `civil_from_unix_secs`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i128 {
    let y = i128::from(year) - i128::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i128::from(month);
    let d = i128::from(day);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Replaces newlines and control characters with spaces to prevent log/title injection.
pub fn sanitize_display_id(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Context bundle for [`process_triggers`].
pub struct TriggerProcessContext<'a> {
    pub triggers_dir: &'a Path,
    pub runs_dir: &'a Path,
    pub now_secs: i64,
    pub now_system: SystemTime,
    pub run_timeout: Duration,
    pub subprocess: SubprocessFn,
    pub notifier: Option<Notifier>,
    pub webhook: Option<WebhookDispatcher>,
    pub speaker: Option<SpeakerDispatcher>,
    pub cancel: Option<CancelSignal>,
}

/// Scans `triggers_dir` in deterministic filename order, quarantining malformed payloads,
/// expiring stale triggers, and dispatching valid triggers via the shared process-tree runner.
pub async fn process_triggers(ctx: TriggerProcessContext<'_>) -> Result<usize, RoutineError> {
    let entries = match std::fs::read_dir(ctx.triggers_dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(RoutineError::Io(err)),
    };

    let mut files: Vec<(String, PathBuf)> = Vec::new();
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
        if !name.ends_with(".json") {
            continue;
        }
        files.push((name, entry.path()));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut dispatched = 0usize;
    for (_, path) in files {
        if ctx.cancel.as_ref().is_some_and(CancelSignal::is_cancelled) {
            break;
        }
        if process_one_trigger(&ctx, &path).await {
            dispatched += 1;
        }
    }
    Ok(dispatched)
}

async fn process_one_trigger(ctx: &TriggerProcessContext<'_>, path: &Path) -> bool {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("routines: trigger {}: stat: {err}", path.display());
            return false;
        }
    };

    let mtime = match meta.modified() {
        Ok(t) => t,
        Err(err) => {
            eprintln!("routines: trigger {}: mtime: {err}", path.display());
            return false;
        }
    };

    // Quiescence guard: skip silently if mtime is in the future (clock rollback)
    // or younger than TRIGGER_MTIME_QUIET_SECS.
    match ctx.now_system.duration_since(mtime) {
        Ok(age) if age >= Duration::from_secs(TRIGGER_MTIME_QUIET_SECS) => {}
        _ => return false,
    }

    let raw = match std::fs::read(path) {
        Ok(data) => data,
        Err(err) => {
            eprintln!("routines: trigger {}: read: {err}", path.display());
            return false;
        }
    };

    let trig: Trigger = match serde_json::from_slice(&raw) {
        Ok(t) => t,
        Err(err) => {
            quarantine(path, "malformed JSON");
            eprintln!(
                "routines: trigger {}: malformed JSON, quarantined: {err}",
                path.display()
            );
            return false;
        }
    };

    if trig.trigger_id.is_empty() || trig.prompt.is_empty() {
        quarantine(path, "missing required fields");
        eprintln!(
            "routines: trigger {}: missing trigger_id or prompt, quarantined",
            path.display()
        );
        return false;
    }

    let created_secs = match trig.created_at.as_deref() {
        Some(ts) if !ts.is_empty() => match parse_rfc3339_to_unix_secs(ts) {
            Ok(secs) => Some(secs),
            Err(err) => {
                quarantine(path, "invalid created_at");
                eprintln!(
                    "routines: trigger {}: invalid created_at, quarantined: {err}",
                    path.display()
                );
                return false;
            }
        },
        _ => None,
    };

    if trig.ttl_minutes > 0
        && let Some(created) = created_secs
    {
        let ttl_secs = i64::try_from(trig.ttl_minutes)
            .unwrap_or(i64::MAX)
            .saturating_mul(60);
        let expiry = created.saturating_add(ttl_secs);
        if ctx.now_secs > expiry {
            let _ = std::fs::remove_file(path);
            eprintln!(
                "routines: trigger {} expired (TTL {}m); deleted",
                sanitize_display_id(&trig.trigger_id),
                trig.ttl_minutes
            );
            return false;
        }
    }

    let display_id = sanitize_display_id(&trig.trigger_id);
    let synth_job = Job {
        name: format!("trigger-{display_id}"),
        schedule: Schedule::parse("@hourly").expect("static schedule"),
        prompt: trig.prompt,
        project_root: trig.project_root.unwrap_or_default(),
        created_at: ctx.now_secs,
        next_run_at: None,
        last_run_at: None,
        last_run_id: String::new(),
        last_status: Status::Scheduled,
        last_error: String::new(),
        max_runs: 1,
        run_count: 0,
        yolo: true,
        notify: NotifyPolicy::Always,
        autopilot: false,
        goal: false,
    };

    let run_id = new_run_id(ctx.now_secs);
    let built = (ctx.subprocess)(&synth_job, &run_id);
    if ctx.cancel.as_ref().is_some_and(CancelSignal::is_cancelled) {
        return false;
    }
    let spec = match built {
        Ok(spec) => spec,
        Err(err) => {
            eprintln!("routines: trigger {display_id}: subprocess build: {err}");
            let _ = std::fs::remove_file(path);
            return false;
        }
    };

    let argv = format_command_argv(&spec);
    let runs_dir_owned = ctx.runs_dir.to_path_buf();
    let run_id_clone = run_id.clone();
    let job_name_clone = synth_job.name.clone();
    let project_root_clone = synth_job.project_root.clone();
    let started_at = ctx.now_secs;
    let recorder = match tokio::task::spawn_blocking(move || {
        RunRecorder::create(
            &runs_dir_owned,
            &run_id_clone,
            &job_name_clone,
            &project_root_clone,
            argv,
            true,
            started_at,
        )
    })
    .await
    {
        Ok(Ok(rec)) => Arc::new(rec),
        _ if ctx.cancel.as_ref().is_some_and(CancelSignal::is_cancelled) => return false,
        Ok(Err(err)) => {
            eprintln!("routines: trigger {display_id}: run record: {err}");
            let _ = std::fs::remove_file(path);
            return false;
        }
        Err(err) => {
            eprintln!("routines: trigger {display_id}: run record join: {err}");
            let _ = std::fs::remove_file(path);
            return false;
        }
    };

    let outcome = execute_process_tree(
        spec,
        Arc::clone(&recorder),
        ctx.run_timeout,
        ctx.cancel.clone(),
        || match std::fs::remove_file(path) {
            Ok(()) => true,
            Err(err) => {
                // An unconsumed request could fire again on every subsequent tick.
                eprintln!("routines: trigger {display_id}: cannot consume request: {err}");
                false
            }
        },
    )
    .await;

    let (status, note) = match outcome {
        ExecOutcome::NotAdmitted => return false,
        ExecOutcome::SpawnFailed(err) => {
            let rec = Arc::clone(&recorder);
            let msg = format!("start: {err}");
            let _ = tokio::task::spawn_blocking(move || {
                let _ = rec.write_failed(-1, 0, &msg);
                let _ = rec.close();
            })
            .await;
            return false;
        }
        ExecOutcome::Exited {
            code: 0,
            duration_ms,
            summary,
        } => {
            let rec = Arc::clone(&recorder);
            let sum_clone = summary.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = rec.write_completed(0, duration_ms, &sum_clone);
                let _ = rec.close();
            })
            .await;
            let body = if summary.is_empty() {
                "trigger completed".to_owned()
            } else {
                summary
            };
            (Status::Completed, body)
        }
        ExecOutcome::Exited {
            code, duration_ms, ..
        } => {
            let err_msg = format!("exit status {code}");
            let rec = Arc::clone(&recorder);
            let msg_clone = err_msg.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = rec.write_failed(code, duration_ms, &msg_clone);
                let _ = rec.close();
            })
            .await;
            (Status::Failed, err_msg)
        }
        ExecOutcome::TimedOut { duration_ms } => {
            let rec = Arc::clone(&recorder);
            let _ = tokio::task::spawn_blocking(move || {
                let _ = rec.write_killed("timeout", duration_ms);
                let _ = rec.close();
            })
            .await;
            (
                Status::Killed,
                format!("killed after {}s (timeout)", duration_ms / 1000),
            )
        }
        ExecOutcome::Cancelled { duration_ms } => {
            let rec = Arc::clone(&recorder);
            let _ = tokio::task::spawn_blocking(move || {
                let _ = rec.write_killed("canceled", duration_ms);
                let _ = rec.close();
            })
            .await;
            (Status::Killed, "canceled mid-run".to_owned())
        }
        ExecOutcome::RuntimeError {
            message,
            duration_ms,
        } => {
            let rec = Arc::clone(&recorder);
            let msg_clone = message.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = rec.write_failed(-1, duration_ms, &msg_clone);
                let _ = rec.close();
            })
            .await;
            (Status::Failed, message)
        }
    };

    let title = format!("arbitrate trigger: {display_id} ({})", status.as_str());
    let event = format!("trigger.{}", status.as_str());
    dispatch_terminal_notifications(
        ctx.notifier.clone(),
        true,
        ctx.webhook.clone(),
        ctx.speaker.clone(),
        event,
        title,
        note,
    )
    .await;

    true
}

fn quarantine(path: &Path, reason: &str) {
    let Some(dir) = path.parent() else {
        let _ = std::fs::remove_file(path);
        return;
    };
    let Some(base) = path.file_name() else {
        let _ = std::fs::remove_file(path);
        return;
    };
    let malformed_dir = dir.join(".malformed");
    if let Err(err) = arbitrate_state::atomic::ensure_dir_0700(&malformed_dir) {
        eprintln!("routines: quarantine mkdir ({reason}): {err}");
        let _ = std::fs::remove_file(path);
        return;
    }
    let dst = malformed_dir.join(base);
    if let Err(err) = std::fs::rename(path, &dst) {
        eprintln!("routines: quarantine rename ({reason}): {err}");
        let _ = std::fs::remove_file(path);
    }
}
