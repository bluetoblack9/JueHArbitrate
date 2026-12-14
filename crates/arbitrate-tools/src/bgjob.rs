//! Session-scoped background and foreground process manager with single-owner
//! verifiable process-tree cleanup and bounded pipe draining.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex::bytes::Regex;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::cancel::CancelSignal;

mod capture;
#[cfg(not(any(unix, windows)))]
mod proc_other;
#[cfg(unix)]
mod proc_unix;
#[cfg(windows)]
mod proc_windows;
mod ring;

pub use capture::{CaptureStatus, CapturedOutput, capture_process};

#[cfg(not(any(unix, windows)))]
pub use proc_other::{PipeReader, ProcessTree};
#[cfg(unix)]
pub use proc_unix::{PipeReader, ProcessTree};
#[cfg(windows)]
pub use proc_windows::{PipeReader, ProcessTree};

use ring::RingBuffer;

pub const DEFAULT_RING_CAP: usize = 64 * 1024;
pub const DEFAULT_FOREGROUND_HEAD_CAP: usize = 8 * 1024;
pub const DEFAULT_MAX_JOBS: usize = 8;
pub const DEFAULT_WAIT_TIMEOUT: Duration = Duration::from_secs(120);
pub const MAX_WAIT_TIMEOUT: Duration = Duration::from_secs(600);
pub const POST_KILL_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);
pub const DESCENDANT_EXIT_TIMEOUT: Duration = Duration::from_secs(2);
pub const PIPE_READER_JOIN_TIMEOUT: Duration = Duration::from_secs(1);
pub const FAILED_CLEANUP_PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// Job lifecycle status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    Terminating,
    Exited,
    Killed,
    CleanupFailed,
}

impl Status {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Terminating => "terminating",
            Self::Exited => "exited",
            Self::Killed => "killed",
            Self::CleanupFailed => "cleanup_failed",
        }
    }

    /// True iff cleanup is verified complete and resources are released.
    pub fn is_terminal_clean(&self) -> bool {
        matches!(self, Self::Exited | Self::Killed)
    }

    /// True while this job must still occupy a concurrency slot (`Running | Terminating | CleanupFailed`).
    pub fn occupies_slot(&self) -> bool {
        !self.is_terminal_clean()
    }
}

/// Reason why [`Manager::wait`] or [`ForegroundJob::wait`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    Exited,
    Matched,
    Timeout,
    Cancelled,
}

impl WaitReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Exited => "exited",
            Self::Matched => "matched",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Snapshot returned by [`Manager::poll`] and [`ForegroundJob::poll`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollResult {
    pub window: Vec<u8>,
    pub dropped: u64,
    pub status: Status,
    pub exit_code: i32,
    pub elapsed: Duration,
    pub cleanup_error: Option<String>,
}

/// Snapshot returned by [`Manager::wait`] and [`ForegroundJob::wait`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitResult {
    pub window: Vec<u8>,
    pub dropped: u64,
    pub status: Status,
    pub exit_code: i32,
    pub elapsed: Duration,
    pub reason: WaitReason,
    pub cleanup_error: Option<String>,
}

/// Foreground output head+tail snapshot preserving the first `head_cap` bytes
/// from byte 0 alongside the trailing ring buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundOutput {
    pub head: Vec<u8>,
    pub tail: Vec<u8>,
    pub total_bytes: u64,
}

impl ForegroundOutput {
    /// Returns the number of bytes genuinely missing between `head` and `tail`.
    ///
    /// Returns `0` whenever `head` and `tail` together cover all output (including
    /// overlap regions such as 65 KiB total with 8 KiB head + 64 KiB tail).
    pub fn capture_gap_bytes(&self) -> u64 {
        self.total_bytes
            .saturating_sub((self.head.len() + self.tail.len()) as u64)
    }
}

/// Process launch specification consumed by [`ProcessTree::spawn`],
/// [`Manager::launch_process`], and [`Manager::spawn_foreground`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Option<Vec<(String, String)>>,
}

/// Structured spawn error carrying any uncleaned process handle that could not be
/// confirmed exited during rollback.
#[derive(Debug)]
pub struct SpawnError {
    pub message: String,
    pub uncleaned: Option<ProcessTree>,
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SpawnError {}

/// Errors produced by [`Manager`] and [`ForegroundJob`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BgJobError {
    TooManyJobs { running: usize, max: usize },
    UnknownJob { id: String, known: Vec<String> },
    InvalidRegex { pattern: String, error: String },
    ShuttingDown,
    SpawnFailed(String),
    KillFailed(String),
    Cancelled(Box<WaitResult>),
}

impl fmt::Display for BgJobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyJobs { running, max } => write!(
                f,
                "bgjob: too many background jobs ({running} running, max {max}); kill or wait for one to finish before starting another"
            ),
            Self::UnknownJob { id, known } => {
                write!(f, "bgjob: unknown job {id:?} (known: {known:?})")
            }
            Self::InvalidRegex { pattern, error } => {
                write!(f, "bgjob: bad until_regex {pattern:?}: {error}")
            }
            Self::ShuttingDown => f.write_str("bgjob: manager is shutting down"),
            Self::SpawnFailed(msg) => write!(f, "bgjob: spawn failed: {msg}"),
            Self::KillFailed(msg) => write!(f, "bgjob: kill failed: {msg}"),
            Self::Cancelled(_) => f.write_str("bgjob: wait cancelled"),
        }
    }
}

impl std::error::Error for BgJobError {}

/// Retryable killer closure for manual in-memory jobs created via [`Manager::launch`].
pub type KillerFn = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

struct JobInner {
    ring: RingBuffer,
    head_cap: usize,
    head: Vec<u8>,
    status: Status,
    exit_code: i32,
    cleanup_error: Option<String>,
    read_cur: u64,
    end: Option<Instant>,
    killer: Option<KillerFn>,
    managed: bool,
    spawn_pending: bool,
    kill_requested: bool,
    kill_gen: u64,
}

/// Handle to one tracked background or foreground job.
pub struct Job {
    id: String,
    command: String,
    start: Instant,
    inner: Mutex<JobInner>,
    seq_tx: watch::Sender<u64>,
    kill_tx: watch::Sender<u64>,
}

impl fmt::Debug for Job {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("Job")
            .field("id", &self.id)
            .field("command", &self.command)
            .field("status", &guard.status)
            .field("exit_code", &guard.exit_code)
            .field("managed", &guard.managed)
            .field("spawn_pending", &guard.spawn_pending)
            .finish()
    }
}

impl Job {
    fn new_internal(
        id: String,
        command: String,
        ring_cap: usize,
        head_cap: usize,
        managed: bool,
        spawn_pending: bool,
    ) -> Arc<Self> {
        let (seq_tx, _) = watch::channel(0u64);
        let (kill_tx, _) = watch::channel(0u64);
        Arc::new(Self {
            id,
            command,
            start: Instant::now(),
            inner: Mutex::new(JobInner {
                ring: RingBuffer::new(ring_cap),
                head_cap,
                head: Vec::new(),
                status: Status::Running,
                exit_code: 0,
                cleanup_error: None,
                read_cur: 0,
                end: None,
                killer: None,
                managed,
                spawn_pending,
                kill_requested: false,
                kill_gen: 0,
            }),
            seq_tx,
            kill_tx,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn status(&self) -> Status {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).status
    }

    pub fn cleanup_error(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cleanup_error
            .clone()
    }

    /// Appends bytes to the output ring buffer (and foreground head buffer when configured)
    /// and notifies any active waiters.
    ///
    /// Manual-job API: no-op on process-managed jobs created via [`Manager::launch_process`]
    /// or [`Manager::spawn_foreground`].
    pub fn write_output(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.managed {
            return;
        }
        Self::write_output_locked(&mut guard, data);
        drop(guard);
        self.bump_seq();
    }

    pub(crate) fn append_output_internal(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::write_output_locked(&mut guard, data);
        drop(guard);
        self.bump_seq();
    }

    fn write_output_locked(guard: &mut JobInner, data: &[u8]) {
        if guard.head_cap > 0 && guard.head.len() < guard.head_cap {
            let take = (guard.head_cap - guard.head.len()).min(data.len());
            guard.head.extend_from_slice(&data[..take]);
        }
        guard.ring.write(data);
    }

    /// Registers a retryable killer closure for manual jobs created via [`Manager::launch`].
    ///
    /// Manual-job API: no-op on process-managed jobs.
    pub fn set_killer(&self, killer: KillerFn) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.managed {
            return;
        }
        guard.killer = Some(killer);
    }

    /// Marks a manual job exited with `exit_code`.
    ///
    /// Manual-job API: no-op if already transitioned or if this job is process-managed
    /// (created via [`Manager::launch_process`] or [`Manager::spawn_foreground`]).
    pub fn finish(&self, exit_code: i32) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.managed || guard.status != Status::Running {
            return;
        }
        guard.status = Status::Exited;
        guard.exit_code = exit_code;
        guard.end = Some(Instant::now());
        drop(guard);
        self.bump_seq();
    }

    fn bump_seq(&self) {
        self.seq_tx.send_modify(|s| *s = s.wrapping_add(1));
    }

    fn poll_snapshot(&self) -> PollResult {
        self.snapshot(true)
    }

    pub(crate) fn status_snapshot(&self) -> PollResult {
        self.snapshot(false)
    }

    fn snapshot(&self, read_output: bool) -> PollResult {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (window, dropped) = if read_output {
            let (window, new_cur, dropped) = guard.ring.read_from(guard.read_cur);
            guard.read_cur = new_cur;
            (window, dropped)
        } else {
            (Vec::new(), 0)
        };
        let elapsed = guard.end.map_or_else(
            || self.start.elapsed(),
            |e| e.saturating_duration_since(self.start),
        );
        PollResult {
            window,
            dropped,
            status: guard.status,
            exit_code: guard.exit_code,
            elapsed,
            cleanup_error: guard.cleanup_error.clone(),
        }
    }

    fn wait_snapshot(&self, reason: WaitReason) -> WaitResult {
        let p = self.poll_snapshot();
        WaitResult {
            window: p.window,
            dropped: p.dropped,
            status: p.status,
            exit_code: p.exit_code,
            elapsed: p.elapsed,
            reason,
            cleanup_error: p.cleanup_error,
        }
    }

    fn head_tail_snapshot(&self) -> ForegroundOutput {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        ForegroundOutput {
            head: guard.head.clone(),
            tail: guard.ring.snapshot(),
            total_bytes: guard.ring.total(),
        }
    }

    fn matches_regex(&self, re: &Regex) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        re.is_match(&guard.ring.snapshot())
    }

    fn publish_terminal(
        &self,
        status: Status,
        exit_code: Option<i32>,
        cleanup_error: Option<String>,
    ) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.spawn_pending = false;
        guard.status = status;
        if let Some(code) = exit_code {
            guard.exit_code = code;
        }
        guard.cleanup_error = cleanup_error;
        if status.is_terminal_clean() && guard.end.is_none() {
            guard.end = Some(Instant::now());
        }
        drop(guard);
        self.bump_seq();
    }

    pub(crate) fn request_managed_kill(&self) {
        let next_gen = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.status.is_terminal_clean() {
                return;
            }
            guard.kill_requested = true;
            guard.status = Status::Terminating;
            guard.kill_gen = guard.kill_gen.wrapping_add(1);
            guard.kill_gen
        };
        let _ = self.kill_tx.send_replace(next_gen);
        self.bump_seq();
    }

    pub(crate) async fn kill_self(&self) -> Result<(), BgJobError> {
        let (managed, already_clean, manual_killer) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.status.is_terminal_clean() {
                return Ok(());
            }
            if guard.managed {
                if guard.status != Status::Terminating {
                    guard.kill_requested = true;
                    guard.status = Status::Terminating;
                    guard.kill_gen = guard.kill_gen.wrapping_add(1);
                    let g = guard.kill_gen;
                    drop(guard);
                    let _ = self.kill_tx.send_replace(g);
                    self.bump_seq();
                }
                (true, false, None)
            } else if guard.status == Status::Terminating {
                (false, false, None)
            } else {
                guard.status = Status::Terminating;
                let k = guard.killer.clone();
                (false, false, k)
            }
        };

        if already_clean {
            return Ok(());
        }

        if !managed {
            if let Some(killer) = manual_killer {
                match killer() {
                    Ok(()) => {
                        self.publish_terminal(Status::Killed, None, None);
                        return Ok(());
                    }
                    Err(err) => {
                        self.publish_terminal(Status::CleanupFailed, None, Some(err.clone()));
                        return Err(BgJobError::KillFailed(err));
                    }
                }
            } else {
                // If another concurrent caller set Terminating, wait for it; otherwise no killer -> Killed.
                let is_still_terminating = self.status() == Status::Terminating;
                if is_still_terminating {
                    // Check if killer was None
                    let has_killer = self
                        .inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .killer
                        .is_some();
                    if !has_killer {
                        self.publish_terminal(Status::Killed, None, None);
                        return Ok(());
                    }
                }
            }
        }

        // Wait until status leaves Status::Terminating (for managed jobs or concurrent manual kill).
        let mut rx = self.seq_tx.subscribe();
        loop {
            let _ = *rx.borrow_and_update();
            let (st, err) = {
                let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                (guard.status, guard.cleanup_error.clone())
            };
            if st != Status::Terminating {
                return if st.is_terminal_clean() {
                    Ok(())
                } else {
                    Err(BgJobError::KillFailed(
                        err.unwrap_or_else(|| "cleanup failed".into()),
                    ))
                };
            }
            if rx.changed().await.is_err() {
                return Err(BgJobError::KillFailed(
                    "job notification channel closed".into(),
                ));
            }
        }
    }

    async fn wait_self(
        &self,
        until_regex: Option<&str>,
        timeout: Option<Duration>,
        cancel: Option<CancelSignal>,
    ) -> Result<WaitResult, BgJobError> {
        let re = match until_regex {
            Some(pat) if !pat.is_empty() => {
                let compiled = Regex::new(pat).map_err(|e| BgJobError::InvalidRegex {
                    pattern: pat.to_string(),
                    error: e.to_string(),
                })?;
                Some(compiled)
            }
            _ => None,
        };

        let effective_timeout = match timeout {
            None => DEFAULT_WAIT_TIMEOUT,
            Some(d) if d.is_zero() => DEFAULT_WAIT_TIMEOUT,
            Some(d) if d > MAX_WAIT_TIMEOUT => MAX_WAIT_TIMEOUT,
            Some(d) => d,
        };

        // Fast paths before blocking
        if let Some(ref re) = re
            && self.matches_regex(re)
        {
            return Ok(self.wait_snapshot(WaitReason::Matched));
        }
        if self.status().is_terminal_clean() || self.status() == Status::CleanupFailed {
            return Ok(self.wait_snapshot(WaitReason::Exited));
        }

        let mut seq_rx = self.seq_tx.subscribe();
        let deadline = tokio::time::sleep(effective_timeout);
        tokio::pin!(deadline);

        loop {
            let _ = *seq_rx.borrow_and_update();
            if let Some(ref re) = re
                && self.matches_regex(re)
            {
                return Ok(self.wait_snapshot(WaitReason::Matched));
            }
            let st = self.status();
            if st.is_terminal_clean() || st == Status::CleanupFailed {
                return Ok(self.wait_snapshot(WaitReason::Exited));
            }
            if let Some(ref c) = cancel
                && c.is_cancelled()
            {
                return Err(BgJobError::Cancelled(Box::new(
                    self.wait_snapshot(WaitReason::Cancelled),
                )));
            }

            tokio::select! {
                res = seq_rx.changed() => {
                    if res.is_err() {
                        return Ok(self.wait_snapshot(WaitReason::Exited));
                    }
                }
                _ = &mut deadline => {
                    return Ok(self.wait_snapshot(WaitReason::Timeout));
                }
                _ = async {
                    match &cancel {
                        Some(c) => c.cancelled().await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    return Err(BgJobError::Cancelled(Box::new(
                        self.wait_snapshot(WaitReason::Cancelled),
                    )));
                }
            }
        }
    }
}

/// Session-tracked foreground process handle preserving 8 KiB head + 64 KiB tail.
#[derive(Debug, Clone)]
pub struct ForegroundJob {
    job: Arc<Job>,
}

impl ForegroundJob {
    pub fn id(&self) -> &str {
        self.job.id()
    }

    pub fn status(&self) -> Status {
        self.job.status()
    }

    pub fn poll(&self) -> PollResult {
        self.job.poll_snapshot()
    }

    pub fn head_tail_snapshot(&self) -> ForegroundOutput {
        self.job.head_tail_snapshot()
    }

    pub async fn wait(
        &self,
        timeout: Option<Duration>,
        cancel: Option<CancelSignal>,
    ) -> Result<WaitResult, BgJobError> {
        self.job.wait_self(None, timeout, cancel).await
    }

    pub async fn kill(&self) -> Result<(), BgJobError> {
        self.job.kill_self().await
    }

    pub(crate) fn request_kill(&self) {
        self.job.request_managed_kill();
    }
}

struct ManagerState {
    jobs: HashMap<String, Arc<Job>>,
    foreground: HashMap<String, Arc<Job>>,
    counter: u64,
    fg_counter: u64,
    shutting_down: bool,
}

/// Session-scoped manager tracking both background and foreground processes.
pub struct Manager {
    state: Mutex<ManagerState>,
    ring_cap: usize,
    max_jobs: usize,
}

impl Default for Manager {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Manager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("Manager")
            .field("jobs_count", &guard.jobs.len())
            .field("foreground_count", &guard.foreground.len())
            .field("shutting_down", &guard.shutting_down)
            .field("ring_cap", &self.ring_cap)
            .field("max_jobs", &self.max_jobs)
            .finish()
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        let all_jobs: Vec<Arc<Job>> = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutting_down = true;
            guard
                .jobs
                .values()
                .chain(guard.foreground.values())
                .cloned()
                .collect()
        };
        for job in all_jobs {
            if job.inner.lock().unwrap_or_else(|e| e.into_inner()).managed {
                job.request_managed_kill();
            } else {
                let killer = {
                    let g = job.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if g.status.occupies_slot() {
                        g.killer.clone()
                    } else {
                        None
                    }
                };
                if let Some(k) = killer {
                    let _ = k();
                }
            }
        }
    }
}

impl Manager {
    pub fn new() -> Self {
        Self::with_config(DEFAULT_RING_CAP, DEFAULT_MAX_JOBS)
    }

    pub fn with_config(ring_cap: usize, max_jobs: usize) -> Self {
        Self {
            state: Mutex::new(ManagerState {
                jobs: HashMap::new(),
                foreground: HashMap::new(),
                counter: 0,
                fg_counter: 0,
                shutting_down: false,
            }),
            ring_cap: if ring_cap == 0 {
                DEFAULT_RING_CAP
            } else {
                ring_cap
            },
            max_jobs: if max_jobs == 0 {
                DEFAULT_MAX_JOBS
            } else {
                max_jobs
            },
        }
    }

    /// Process-agnostic manual job creation (upstream compatibility & unit tests).
    pub fn launch(&self, command: impl Into<String>) -> Result<Arc<Job>, BgJobError> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.shutting_down {
            return Err(BgJobError::ShuttingDown);
        }
        let running = count_occupied_slots(&guard.jobs);
        if running >= self.max_jobs {
            return Err(BgJobError::TooManyJobs {
                running,
                max: self.max_jobs,
            });
        }
        guard.counter += 1;
        let id = format!("bg-{}", guard.counter);
        let job = Job::new_internal(id.clone(), command.into(), self.ring_cap, 0, false, false);
        guard.jobs.insert(id, Arc::clone(&job));
        Ok(job)
    }

    /// Atomically launches a managed background process tracked by a single `process_owner_task`.
    pub fn launch_process(
        &self,
        command: impl Into<String>,
        spec: &SpawnSpec,
    ) -> Result<Arc<Job>, BgJobError> {
        self.launch_process_with_hook(command, spec, || ProcessTree::spawn(spec))
    }

    pub(crate) fn launch_process_with_hook<F>(
        &self,
        command: impl Into<String>,
        _spec: &SpawnSpec,
        spawner: F,
    ) -> Result<Arc<Job>, BgJobError>
    where
        F: FnOnce() -> Result<ProcessTree, SpawnError>,
    {
        let job = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutting_down {
                return Err(BgJobError::ShuttingDown);
            }
            let running = count_occupied_slots(&guard.jobs);
            if running >= self.max_jobs {
                return Err(BgJobError::TooManyJobs {
                    running,
                    max: self.max_jobs,
                });
            }
            guard.counter += 1;
            let id = format!("bg-{}", guard.counter);
            let job = Job::new_internal(id.clone(), command.into(), self.ring_cap, 0, true, true);
            guard.jobs.insert(id, Arc::clone(&job));
            job
        };

        // Pre-spawn kill check: abort with zero OS process created.
        if job
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kill_requested
        {
            job.publish_terminal(Status::Killed, None, None);
            return Err(BgJobError::ShuttingDown);
        }

        match spawner() {
            Ok(tree) => {
                spawn_process_owner(Arc::clone(&job), tree, false);
                let killed_during_spawn = {
                    let mut g = job.inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.spawn_pending = false;
                    g.kill_requested
                };
                if killed_during_spawn {
                    return Err(BgJobError::ShuttingDown);
                }
                Ok(job)
            }
            Err(SpawnError {
                message,
                uncleaned: None,
            }) => {
                {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.jobs.remove(job.id());
                }
                job.publish_terminal(Status::Killed, None, None);
                Err(BgJobError::SpawnFailed(message))
            }
            Err(SpawnError {
                message,
                uncleaned: Some(tree),
            }) => {
                let id = job.id().to_string();
                let was_killed = {
                    let mut g = job.inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.spawn_pending = false;
                    g.cleanup_error = Some(message.clone());
                    if !g.kill_requested {
                        g.status = Status::CleanupFailed;
                    }
                    g.kill_requested
                };
                if !was_killed {
                    job.bump_seq();
                }
                spawn_process_owner(Arc::clone(&job), tree, true);
                Err(BgJobError::SpawnFailed(format!(
                    "job {id} spawn rollback incomplete: {message}"
                )))
            }
        }
    }

    /// Launches a session-tracked foreground process (for Plan 5 foreground `bash`).
    ///
    /// Does NOT occupy a background `max_jobs` slot, preserves the first 8 KiB head
    /// buffer from byte 0 alongside the 64 KiB tail ring, and remains tracked by
    /// [`Manager::shutdown`] for its entire lifecycle until cleanly exited/killed.
    pub fn spawn_foreground(
        &self,
        command: impl Into<String>,
        spec: &SpawnSpec,
    ) -> Result<ForegroundJob, BgJobError> {
        self.spawn_foreground_with_hook(command, spec, || ProcessTree::spawn(spec))
    }

    pub(crate) fn spawn_foreground_with_hook<F>(
        &self,
        command: impl Into<String>,
        _spec: &SpawnSpec,
        spawner: F,
    ) -> Result<ForegroundJob, BgJobError>
    where
        F: FnOnce() -> Result<ProcessTree, SpawnError>,
    {
        let job = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutting_down {
                return Err(BgJobError::ShuttingDown);
            }
            guard.fg_counter += 1;
            let id = format!("fg-{}", guard.fg_counter);
            let job = Job::new_internal(
                id.clone(),
                command.into(),
                self.ring_cap,
                DEFAULT_FOREGROUND_HEAD_CAP,
                true,
                true,
            );
            guard.foreground.insert(id, Arc::clone(&job));
            job
        };

        if job
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kill_requested
        {
            job.publish_terminal(Status::Killed, None, None);
            return Err(BgJobError::ShuttingDown);
        }

        match spawner() {
            Ok(tree) => {
                spawn_process_owner(Arc::clone(&job), tree, false);
                let killed_during_spawn = {
                    let mut g = job.inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.spawn_pending = false;
                    g.kill_requested
                };
                if killed_during_spawn {
                    return Err(BgJobError::ShuttingDown);
                }
                Ok(ForegroundJob { job })
            }
            Err(SpawnError {
                message,
                uncleaned: None,
            }) => {
                {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.foreground.remove(job.id());
                }
                job.publish_terminal(Status::Killed, None, None);
                Err(BgJobError::SpawnFailed(message))
            }
            Err(SpawnError {
                message,
                uncleaned: Some(tree),
            }) => {
                let id = job.id().to_string();
                let was_killed = {
                    let mut g = job.inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.spawn_pending = false;
                    g.cleanup_error = Some(message.clone());
                    if !g.kill_requested {
                        g.status = Status::CleanupFailed;
                    }
                    g.kill_requested
                };
                if !was_killed {
                    job.bump_seq();
                }
                spawn_process_owner(Arc::clone(&job), tree, true);
                Err(BgJobError::SpawnFailed(format!(
                    "foreground job {id} spawn rollback incomplete: {message}"
                )))
            }
        }
    }

    /// Explicitly adopts an externally held uncleaned [`ProcessTree`] under session
    /// ownership in [`Status::CleanupFailed`] (never blocked by `max_jobs`).
    pub fn adopt_uncleaned(
        &self,
        command: impl Into<String>,
        tree: ProcessTree,
        reason: impl Into<String>,
    ) -> Arc<Job> {
        let job = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.counter += 1;
            let id = format!("bg-{}", guard.counter);
            let job = Job::new_internal(id.clone(), command.into(), self.ring_cap, 0, true, false);
            guard.jobs.insert(id, Arc::clone(&job));
            job
        };
        job.publish_terminal(Status::CleanupFailed, None, Some(reason.into()));
        spawn_process_owner(Arc::clone(&job), tree, true);
        job
    }

    pub fn get(&self, id: &str) -> Option<Arc<Job>> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .jobs
            .get(id)
            .or_else(|| guard.foreground.get(id))
            .cloned()
    }

    /// Resolve only the background namespace exposed to the monitor tool.
    pub(crate) fn background_job(&self, id: &str) -> Result<Arc<Job>, BgJobError> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(job) = guard.jobs.get(id) {
            return Ok(Arc::clone(job));
        }
        let mut known: Vec<_> = guard.jobs.keys().cloned().collect();
        known.sort();
        Err(BgJobError::UnknownJob {
            id: id.into(),
            known,
        })
    }

    pub(crate) fn release_foreground(&self, job: &ForegroundJob) {
        if job.status().is_terminal_clean() {
            self.state
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .foreground
                .remove(job.id());
        }
    }

    pub fn poll(&self, id: &str) -> Result<PollResult, BgJobError> {
        let job = self.get_or_unknown(id)?;
        Ok(job.poll_snapshot())
    }

    pub async fn wait(
        &self,
        id: &str,
        until_regex: Option<&str>,
        timeout: Option<Duration>,
        cancel: Option<CancelSignal>,
    ) -> Result<WaitResult, BgJobError> {
        let job = self.get_or_unknown(id)?;
        job.wait_self(until_regex, timeout, cancel).await
    }

    pub async fn kill(&self, id: &str) -> Result<(), BgJobError> {
        let job = self.get_or_unknown(id)?;
        job.kill_self().await
    }

    /// Marks the manager shutting down, terminates every non-clean background and
    /// foreground job (including `spawn_pending`, `Running`, and `CleanupFailed`),
    /// waits for each owner task to settle, and returns any jobs still failing cleanup.
    pub async fn shutdown(&self) -> Vec<(String, BgJobError)> {
        let all_jobs: Vec<(String, Arc<Job>)> = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutting_down = true;
            guard
                .jobs
                .iter()
                .chain(guard.foreground.iter())
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect()
        };

        let mut failures = Vec::new();
        for (id, job) in all_jobs {
            if !job.status().is_terminal_clean()
                && let Err(err) = job.kill_self().await
            {
                failures.push((id, err));
            }
        }
        failures
    }

    fn get_or_unknown(&self, id: &str) -> Result<Arc<Job>, BgJobError> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(j) = guard.jobs.get(id).or_else(|| guard.foreground.get(id)) {
            return Ok(Arc::clone(j));
        }
        let mut known: Vec<String> = guard.jobs.keys().cloned().collect();
        known.sort();
        Err(BgJobError::UnknownJob {
            id: id.to_string(),
            known,
        })
    }
}

fn count_occupied_slots(jobs: &HashMap<String, Arc<Job>>) -> usize {
    jobs.values().filter(|j| j.status().occupies_slot()).count()
}

fn spawn_process_owner(job: Arc<Job>, tree: ProcessTree, initial_cleanup_failed: bool) {
    tokio::spawn(async move {
        process_owner_task(job, tree, initial_cleanup_failed).await;
    });
}

async fn try_join_one(task: &mut Option<JoinHandle<()>>, deadline: tokio::time::Instant) -> bool {
    let Some(handle) = task.as_mut() else {
        return true;
    };
    tokio::select! {
        _ = handle => {
            *task = None;
            true
        }
        _ = tokio::time::sleep_until(deadline) => {
            false
        }
    }
}

/// Bounded join helper that NEVER detaches unexited reader tasks: any task still running
/// after `timeout` stays `Some(JoinHandle)` inside `process_owner_task`.
async fn try_join_pipes_bounded(
    stdout_task: &mut Option<JoinHandle<()>>,
    stderr_task: &mut Option<JoinHandle<()>>,
    stop_tx: &watch::Sender<bool>,
    signal_stop: bool,
    timeout: Duration,
) -> bool {
    if signal_stop {
        let _ = stop_tx.send_replace(true);
    }
    let deadline = tokio::time::Instant::now() + timeout;
    let out_ok = try_join_one(stdout_task, deadline).await;
    let err_ok = try_join_one(stderr_task, deadline).await;
    out_ok && err_ok
}

async fn process_owner_task(job: Arc<Job>, mut tree: ProcessTree, initial_cleanup_failed: bool) {
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut stdout_task = tree.take_stdout().map(|r| {
        let j = Arc::clone(&job);
        let rx = stop_rx.clone();
        tokio::spawn(async move { r.pump_to_job(j, rx).await })
    });
    let mut stderr_task = tree.take_stderr().map(|r| {
        let j = Arc::clone(&job);
        let rx = stop_rx.clone();
        tokio::spawn(async move { r.pump_to_job(j, rx).await })
    });

    let mut kill_rx = job.kill_tx.subscribe();
    let mut handled_kill_gen: u64 = 0;
    let mut natural_exit_code: Option<i32> = None;

    if !initial_cleanup_failed {
        let already_killed = *kill_rx.borrow_and_update();
        if already_killed > handled_kill_gen {
            handled_kill_gen = already_killed;
            if finalize_kill(
                &job,
                &mut tree,
                &mut stdout_task,
                &mut stderr_task,
                &stop_tx,
            )
            .await
            {
                return;
            }
        } else {
            let outcome = tokio::select! {
                res = tree.wait_leader_exit() => Ok(res),
                _ = async {
                    loop {
                        if *kill_rx.borrow_and_update() > handled_kill_gen {
                            break;
                        }
                        if kill_rx.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                } => Err(()),
            };

            match outcome {
                Err(()) => {
                    handled_kill_gen = *kill_rx.borrow_and_update();
                    if finalize_kill(
                        &job,
                        &mut tree,
                        &mut stdout_task,
                        &mut stderr_task,
                        &stop_tx,
                    )
                    .await
                    {
                        return;
                    }
                }
                Ok(wait_res) => {
                    let code = wait_res.unwrap_or(-1);
                    natural_exit_code = Some(code);
                    // Wait up to POST_KILL_PIPE_DRAIN_GRACE (250ms) for natural pipe EOF.
                    let early_eof = try_join_pipes_bounded(
                        &mut stdout_task,
                        &mut stderr_task,
                        &stop_tx,
                        false,
                        POST_KILL_PIPE_DRAIN_GRACE,
                    )
                    .await;

                    // BOTH early-EOF (Branch A) and timeout (Branch B) unconditionally run
                    // terminate_and_verify_reap() so stdio-closed grandchildren are reaped too!
                    let cleanup = tree.terminate_and_verify_reap().await;
                    let pipes_done = if early_eof {
                        true
                    } else {
                        let drain = if cleanup.is_ok() {
                            PIPE_READER_JOIN_TIMEOUT
                        } else {
                            FAILED_CLEANUP_PIPE_DRAIN_TIMEOUT
                        };
                        try_join_pipes_bounded(
                            &mut stdout_task,
                            &mut stderr_task,
                            &stop_tx,
                            true,
                            drain,
                        )
                        .await
                    };

                    match (cleanup, pipes_done) {
                        (Ok(()), true) => {
                            job.publish_terminal(Status::Exited, Some(code), None);
                            return;
                        }
                        (Err(err), _) => {
                            job.publish_terminal(Status::CleanupFailed, Some(code), Some(err));
                        }
                        (Ok(()), false) => {
                            job.publish_terminal(
                                Status::CleanupFailed,
                                Some(code),
                                Some("pipe reader tasks did not exit within join timeout".into()),
                            );
                        }
                    }
                }
            }
        }
    }

    // Retry loop for CleanupFailed: retains `tree` and any remaining `stdout_task`/`stderr_task`.
    loop {
        let cur_gen = *kill_rx.borrow_and_update();
        if cur_gen <= handled_kill_gen && kill_rx.changed().await.is_err() {
            break;
        }
        handled_kill_gen = *kill_rx.borrow_and_update();

        let cleanup = tree.terminate_and_verify_reap().await;
        let drain = if cleanup.is_ok() {
            PIPE_READER_JOIN_TIMEOUT
        } else {
            FAILED_CLEANUP_PIPE_DRAIN_TIMEOUT
        };
        let pipes_done =
            try_join_pipes_bounded(&mut stdout_task, &mut stderr_task, &stop_tx, true, drain).await;

        match (cleanup, pipes_done) {
            (Ok(()), true) => {
                let final_st = if natural_exit_code.is_some() {
                    Status::Exited
                } else {
                    Status::Killed
                };
                job.publish_terminal(final_st, natural_exit_code, None);
                return;
            }
            (Err(err), _) => {
                job.publish_terminal(Status::CleanupFailed, natural_exit_code, Some(err));
            }
            (Ok(()), false) => {
                job.publish_terminal(
                    Status::CleanupFailed,
                    natural_exit_code,
                    Some("pipe reader tasks still active after retry".into()),
                );
            }
        }
    }
}

async fn finalize_kill(
    job: &Arc<Job>,
    tree: &mut ProcessTree,
    stdout_task: &mut Option<JoinHandle<()>>,
    stderr_task: &mut Option<JoinHandle<()>>,
    stop_tx: &watch::Sender<bool>,
) -> bool {
    let cleanup = tree.terminate_and_verify_reap().await;
    let drain = if cleanup.is_ok() {
        PIPE_READER_JOIN_TIMEOUT
    } else {
        FAILED_CLEANUP_PIPE_DRAIN_TIMEOUT
    };
    let pipes_done = try_join_pipes_bounded(stdout_task, stderr_task, stop_tx, true, drain).await;
    match (cleanup, pipes_done) {
        (Ok(()), true) => {
            job.publish_terminal(Status::Killed, None, None);
            true
        }
        (Err(err), _) => {
            job.publish_terminal(Status::CleanupFailed, None, Some(err));
            false
        }
        (Ok(()), false) => {
            job.publish_terminal(
                Status::CleanupFailed,
                None,
                Some("pipe reader tasks did not exit after kill".into()),
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[tokio::test]
    async fn startup_and_shutdown_interleaving_waits_for_owner_cleanup() {
        let m = Arc::new(Manager::new());
        let entered_spawn = Arc::new(Barrier::new(2));
        let release_spawn = Arc::new(Barrier::new(2));

        let m_spawn = Arc::clone(&m);
        let b_enter = Arc::clone(&entered_spawn);
        let b_release = Arc::clone(&release_spawn);

        #[cfg(unix)]
        let spec = SpawnSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "sleep 30".into()],
            cwd: None,
            env: None,
        };
        #[cfg(windows)]
        let spec = SpawnSpec {
            program: "cmd.exe".into(),
            args: vec!["/C".into(), "ping -n 30 127.0.0.1 >nul".into()],
            cwd: None,
            env: None,
        };
        let spec_c = spec.clone();

        // Spawn foreground job on a blocking thread so it pauses inside spawner while
        // shutdown() runs concurrently and sees `spawn_pending == true`.
        let spawner_task = tokio::task::spawn_blocking(move || {
            m_spawn.spawn_foreground_with_hook("fg-interleave", &spec_c, || {
                b_enter.wait();
                b_release.wait();
                // Simulate rollback failure returning uncleaned tree
                let tree = ProcessTree::spawn(&spec_c).unwrap();
                Err(SpawnError {
                    message: "simulated rollback fail".into(),
                    uncleaned: Some(tree),
                })
            })
        });

        // Wait until placeholder is registered in `state.foreground` with spawn_pending=true
        entered_spawn.wait();

        // Start shutdown while spawn is still mid-flight
        let m_shut = Arc::clone(&m);
        let shut_task = tokio::spawn(async move { m_shut.shutdown().await });

        // Give shutdown a moment to mark shutting_down & enter Terminating wait on fg-1
        tokio::time::sleep(Duration::from_millis(30)).await;
        // Release spawner -> hands uncleaned tree to owner -> shutdown drives cleanup to Killed!
        release_spawn.wait();

        let spawn_res = spawner_task.await.unwrap();
        assert!(matches!(spawn_res, Err(BgJobError::SpawnFailed(_))));
        let shut_errs = shut_task.await.unwrap();
        assert!(
            shut_errs.is_empty(),
            "shutdown should have waited for and cleaned up the foreground uncleaned tree: {shut_errs:?}"
        );
        assert_eq!(m.get("fg-1").unwrap().status(), Status::Killed);
    }

    #[tokio::test]
    async fn bounded_pipe_join_retains_unexited_handle_and_releases_slot_only_when_done() {
        let (stop_tx, _stop_rx) = watch::channel(false);
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        // Simulate a stubborn reader task that ignores stop_tx until `tx` fires
        let mut stdout_task = Some(tokio::spawn(async move {
            let _ = rx.await;
        }));
        let mut stderr_task: Option<JoinHandle<()>> = None;

        let start = Instant::now();
        let done1 = try_join_pipes_bounded(
            &mut stdout_task,
            &mut stderr_task,
            &stop_tx,
            true,
            Duration::from_millis(60),
        )
        .await;
        assert!(!done1);
        assert!(start.elapsed() < Duration::from_millis(400));
        assert!(
            stdout_task.is_some(),
            "unexited reader handle MUST be retained, never detached"
        );

        // Now let the reader exit and retry join -> becomes None and returns true
        let _ = tx.send(());
        let done2 = try_join_pipes_bounded(
            &mut stdout_task,
            &mut stderr_task,
            &stop_tx,
            true,
            Duration::from_secs(1),
        )
        .await;
        assert!(done2);
        assert!(stdout_task.is_none());
    }
}
