//! Per-run JSONL event log (`runs/<run_id>.jsonl`, schema v1) and run ID generation.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use arbitrate_state::atomic::{ensure_dir_0700, format_compact_utc, random_bytes_8};

use super::job::SCHEMA_VERSION;
use super::store::ClockFn;

static FALLBACK_SEQ: AtomicU64 = AtomicU64::new(1);

/// Generates a unique `YYYYMMDD-HHMMSS-<16 lowercase hex>` run identifier.
pub fn new_run_id(now_unix_secs: i64) -> String {
    let prefix =
        format_compact_utc(now_unix_secs).unwrap_or_else(|_| format!("ts-{now_unix_secs}"));
    let bytes = random_bytes_8().unwrap_or_else(|_| {
        let seq = FALLBACK_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let pid = u64::from(std::process::id());
        let mixed =
            seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ nanos.rotate_left(17) ^ pid.rotate_left(33);
        mixed.to_be_bytes()
    });
    let mut id = String::with_capacity(prefix.len() + 1 + 16);
    id.push_str(&prefix);
    id.push('-');
    for b in bytes {
        let _ = write!(&mut id, "{b:02x}");
    }
    id
}

#[derive(Serialize)]
struct RunHeader<'a> {
    schema_version: u32,
    run_id: &'a str,
    job_name: &'a str,
    started_at: i64,
    #[serde(skip_serializing_if = "str::is_empty")]
    project_root: &'a str,
    command: &'a [String],
    #[serde(skip_serializing_if = "is_false")]
    yolo: bool,
}

#[derive(Serialize)]
struct StreamEvent<'a> {
    event: &'static str,
    ts: i64,
    data: &'a str,
}

#[derive(Serialize)]
struct CompletedEvent<'a> {
    event: &'static str,
    ts: i64,
    exit_code: i32,
    duration_ms: u64,
    summary: &'a str,
}

#[derive(Serialize)]
struct FailedEvent<'a> {
    event: &'static str,
    ts: i64,
    exit_code: i32,
    duration_ms: u64,
    error: &'a str,
}

#[derive(Serialize)]
struct KilledEvent<'a> {
    event: &'static str,
    ts: i64,
    reason: &'a str,
    duration_ms: u64,
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn validate_run_id(run_id: &str) -> io::Result<()> {
    let mut comps = Path::new(run_id).components();
    let is_single_normal = matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(_)), None)
    );
    if run_id.is_empty()
        || !is_single_normal
        || run_id.contains(['/', '\\', ':', '\0'])
        || run_id.contains("..")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("routines: invalid run_id {run_id:?}"),
        ));
    }
    Ok(())
}

/// Concurrent-safe JSONL event recorder for a single cron or trigger run.
pub struct RunRecorder {
    path: PathBuf,
    run_id: String,
    file: Mutex<Option<File>>,
    clock: ClockFn,
}

impl RunRecorder {
    pub fn create(
        runs_dir: &Path,
        run_id: &str,
        job_name: &str,
        project_root: &str,
        command: Vec<String>,
        yolo: bool,
        started_at: i64,
    ) -> io::Result<Self> {
        Self::with_clock(
            runs_dir,
            run_id,
            job_name,
            project_root,
            command,
            yolo,
            started_at,
            Arc::new(arbitrate_state::atomic::unix_now_secs),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_clock(
        runs_dir: &Path,
        run_id: &str,
        job_name: &str,
        project_root: &str,
        command: Vec<String>,
        yolo: bool,
        started_at: i64,
        clock: ClockFn,
    ) -> io::Result<Self> {
        if runs_dir.as_os_str().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "routines: run recorder requires non-empty runs_dir",
            ));
        }
        validate_run_id(run_id)?;
        if job_name.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "routines: run recorder requires non-empty job_name",
            ));
        }

        ensure_dir_0700(runs_dir)?;
        let path = runs_dir.join(format!("{run_id}.jsonl"));

        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&path)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(err) = file.set_permissions(std::fs::Permissions::from_mode(0o600)) {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(err);
            }
        }

        let header = RunHeader {
            schema_version: SCHEMA_VERSION,
            run_id,
            job_name,
            started_at,
            project_root,
            command: &command,
            yolo,
        };
        let mut line = serde_json::to_string(&header)
            .map_err(|err| io::Error::other(format!("encode run header: {err}")))?;
        line.push('\n');

        if let Err(err) = file.write_all(line.as_bytes()).and_then(|()| file.flush()) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(err);
        }

        Ok(Self {
            path,
            run_id: run_id.to_owned(),
            file: Mutex::new(Some(file)),
            clock,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn write_stdout(&self, data: &str) -> io::Result<()> {
        self.write_event_with_ts(|ts| StreamEvent {
            event: "stdout",
            ts,
            data,
        })
    }

    pub fn write_stderr(&self, data: &str) -> io::Result<()> {
        self.write_event_with_ts(|ts| StreamEvent {
            event: "stderr",
            ts,
            data,
        })
    }

    pub fn write_completed(
        &self,
        exit_code: i32,
        duration_ms: u64,
        summary: &str,
    ) -> io::Result<()> {
        self.write_event_with_ts(|ts| CompletedEvent {
            event: "completed",
            ts,
            exit_code,
            duration_ms,
            summary,
        })
    }

    pub fn write_failed(&self, exit_code: i32, duration_ms: u64, error: &str) -> io::Result<()> {
        self.write_event_with_ts(|ts| FailedEvent {
            event: "failed",
            ts,
            exit_code,
            duration_ms,
            error,
        })
    }

    pub fn write_killed(&self, reason: &str, duration_ms: u64) -> io::Result<()> {
        self.write_event_with_ts(|ts| KilledEvent {
            event: "killed",
            ts,
            reason,
            duration_ms,
        })
    }

    pub fn close(&self) -> io::Result<()> {
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut file) = guard.take() {
            file.flush()?;
        }
        Ok(())
    }

    fn write_event_with_ts<T: Serialize>(&self, build: impl FnOnce(i64) -> T) -> io::Result<()> {
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let Some(file) = guard.as_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "routines: run recorder already closed",
            ));
        };
        let event = build((self.clock)());
        let mut line = serde_json::to_string(&event)
            .map_err(|err| io::Error::other(format!("encode run event: {err}")))?;
        line.push('\n');
        file.write_all(line.as_bytes())?;
        file.flush()
    }
}
