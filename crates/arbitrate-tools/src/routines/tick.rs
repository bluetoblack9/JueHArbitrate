//! Concurrent `tick` scheduler, manual `run_one` launcher, and shared process-tree executor.

use std::future::pending;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::mpsc;
use tokio::task::JoinSet;

use arbitrate_core::paths::Paths;

use crate::bgjob::{
    DESCENDANT_EXIT_TIMEOUT, POST_KILL_PIPE_DRAIN_GRACE, PipeReader, ProcessTree, SpawnSpec,
};
use crate::cancel::CancelSignal;
use crate::registry::floor_char_boundary;

use super::RoutineError;
use super::flock::FileLock;
use super::gc::{GcOptions, gc_malformed_triggers, gc_runs};
use super::job::{Job, Status, validate_name};
use super::notify::{
    Notifier, SpeakerDispatcher, WebhookDispatcher, dispatch_terminal_notifications, noop_notifier,
    should_notify,
};
use super::run::{RunRecorder, new_run_id};
use super::store::{MarkRunOutcome, Store};
use super::subprocess::{SubprocessFn, default_subprocess_spec};
use super::trigger::{TriggerProcessContext, process_triggers};

/// Default per-run wall-clock timeout (30 minutes).
pub const DEFAULT_RUN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Maximum UTF-8 byte budget for stdout summary head.
pub const SUMMARY_HEAD_BYTES: usize = 1024;

const CLEANUP_BUDGET: Duration =
    Duration::from_millis(DESCENDANT_EXIT_TIMEOUT.as_millis() as u64 * 3);

/// Clock provider returning `(unix_secs, SystemTime)` for deterministic tests.
pub type TickClockFn = Arc<dyn Fn() -> (i64, SystemTime) + Send + Sync>;

/// Options controlling [`tick`] and [`run_one`].
#[derive(Clone, Default)]
pub struct TickOptions {
    pub clock: Option<TickClockFn>,
    pub subprocess: Option<SubprocessFn>,
    pub run_timeout: Option<Duration>,
    pub cron_dir: Option<PathBuf>,
    pub notifier: Option<Notifier>,
    pub webhook: Option<WebhookDispatcher>,
    pub speaker: Option<SpeakerDispatcher>,
}

async fn snapshot(
    store: &Arc<Store>,
    cancel: Option<&CancelSignal>,
) -> Result<Vec<Job>, RoutineError> {
    loop {
        if cancel.is_some_and(CancelSignal::is_cancelled) {
            return Err(RoutineError::Cancelled {
                partial: TickResult::default(),
            });
        }
        let reader = store.clone();
        let list = tokio::task::spawn_blocking(move || reader.try_list())
            .await
            .map_err(|e| RoutineError::Other(format!("routines: store list join: {e}")))??;
        if let Some(jobs) = list {
            return Ok(jobs);
        }
        tokio::select! {
            _ = cancelled(cancel) => return Err(RoutineError::Cancelled { partial: TickResult::default() }),
            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
    }
}

/// Summary returned by [`tick`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickResult {
    pub skipped: bool,
    pub considered: usize,
    pub fired: usize,
    pub triggers_dispatched: usize,
    pub gc_removed: usize,
}

/// Outcome returned by [`run_one`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOneOutcome {
    SkippedLockHeld,
    Ran { run_id: String, status: Status },
}

#[derive(Debug)]
pub(crate) enum ExecOutcome {
    NotAdmitted,
    SpawnFailed(String),
    Exited {
        code: i32,
        duration_ms: u64,
        summary: String,
    },
    TimedOut {
        duration_ms: u64,
    },
    Cancelled {
        duration_ms: u64,
    },
    RuntimeError {
        message: String,
        duration_ms: u64,
    },
}

struct TickPaths {
    cron_dir: PathBuf,
    runs_dir: PathBuf,
    triggers_dir: PathBuf,
    tick_lock_path: PathBuf,
    env_path: PathBuf,
}

fn resolve_tick_paths(opts: &TickOptions) -> Result<TickPaths, RoutineError> {
    if let Some(ref cron_dir) = opts.cron_dir {
        return Ok(TickPaths {
            runs_dir: cron_dir.join("runs"),
            triggers_dir: cron_dir.join("triggers"),
            tick_lock_path: cron_dir.join("tick.lock"),
            env_path: cron_dir.join("env"),
            cron_dir: cron_dir.clone(),
        });
    }
    let paths = Paths::resolve().map_err(|err| RoutineError::Other(err.to_string()))?;
    Ok(TickPaths {
        cron_dir: paths.cron_dir(),
        runs_dir: paths.cron_runs(),
        triggers_dir: paths.cron_triggers(),
        tick_lock_path: paths.cron_tick_lock(),
        env_path: paths.cron_env(),
    })
}

fn resolve_now(opts: &TickOptions) -> (i64, SystemTime) {
    if let Some(ref clock) = opts.clock {
        clock()
    } else {
        (arbitrate_state::atomic::unix_now_secs(), SystemTime::now())
    }
}

fn resolve_timeout(opts: &TickOptions) -> Duration {
    opts.run_timeout
        .filter(|d| !d.is_zero())
        .unwrap_or(DEFAULT_RUN_TIMEOUT)
}

fn resolve_subprocess(opts: &TickOptions, env_path: PathBuf) -> SubprocessFn {
    if let Some(ref sub) = opts.subprocess {
        return Arc::clone(sub);
    }
    Arc::new(move |job: &Job, _run_id: &str| {
        let bin = std::env::current_exe()
            .map_err(|err| format!("routines: locate arbitrate binary: {err}"))?;
        let base_env: Vec<(String, String)> = std::env::vars_os()
            .filter_map(|(k, v)| {
                let k = k.into_string().ok()?;
                let v = v.into_string().ok()?;
                if k.is_empty() || k.contains(['=', '\0']) || v.contains('\0') {
                    return None;
                }
                Some((k, v))
            })
            .collect();
        default_subprocess_spec(&bin, &env_path, &base_env, job)
    })
}

fn resolve_notifier(opts: &TickOptions) -> Notifier {
    opts.notifier.clone().unwrap_or_else(noop_notifier)
}

/// Executes one complete scan-fire-trigger-GC tick cycle.
pub async fn tick(
    store: Arc<Store>,
    opts: TickOptions,
    cancel: Option<CancelSignal>,
) -> Result<TickResult, RoutineError> {
    if cancel.as_ref().is_some_and(CancelSignal::is_cancelled) {
        return Err(RoutineError::Cancelled {
            partial: TickResult::default(),
        });
    }

    let tp = resolve_tick_paths(&opts)?;

    // 1. Non-blocking global tick.lock acquisition.
    let tick_lock_path = tp.tick_lock_path.clone();
    let tick_lock = tokio::task::spawn_blocking(move || FileLock::try_lock(&tick_lock_path))
        .await
        .map_err(|err| RoutineError::Other(format!("routines: tick.lock join: {err}")))??;
    let Some(tick_lock) = tick_lock else {
        return Ok(TickResult {
            skipped: true,
            ..TickResult::default()
        });
    };

    // 2. Load jobs and filter due jobs under `now`.
    let jobs = snapshot(&store, cancel.as_ref()).await?;
    let (now_secs, now_sys) = resolve_now(&opts);

    if cancel.as_ref().is_some_and(CancelSignal::is_cancelled) {
        let _ = tick_lock.unlock();
        return Err(RoutineError::Cancelled {
            partial: TickResult {
                considered: jobs.len(),
                ..TickResult::default()
            },
        });
    }

    let due: Vec<Job> = jobs
        .iter()
        .filter(|job| job.next_run_at.is_none_or(|t| t <= now_secs))
        .cloned()
        .collect();

    let mut res = TickResult {
        skipped: false,
        considered: jobs.len(),
        fired: due.len(),
        triggers_dispatched: 0,
        gc_removed: 0,
    };

    let sub_fn = resolve_subprocess(&opts, tp.env_path.clone());
    let run_timeout = resolve_timeout(&opts);
    let notifier = resolve_notifier(&opts);
    let webhook = opts.webhook.clone();
    let speaker = opts.speaker.clone();

    // 3. Fan out due jobs concurrently in JoinSet.
    let mut join_set = JoinSet::new();
    for job in due {
        let store_c = Arc::clone(&store);
        let runs_dir_c = tp.runs_dir.clone();
        let sub_c = Arc::clone(&sub_fn);
        let notif_c = Arc::clone(&notifier);
        let wh_c = webhook.clone();
        let sp_c = speaker.clone();
        let cancel_c = cancel.clone();
        join_set.spawn(async move {
            run_job_locked(
                store_c,
                runs_dir_c,
                Launch::Due(Box::new(job)),
                now_secs,
                run_timeout,
                sub_c,
                notif_c,
                wh_c,
                sp_c,
                cancel_c,
            )
            .await
        });
    }
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(Ok(_)) => {}
            Ok(Err(RoutineError::Cancelled { .. })) => res.fired = res.fired.saturating_sub(1),
            Ok(Err(err)) => eprintln!("routines: scheduled job: {err}"),
            Err(err) => eprintln!("routines: job task: {err}"),
        }
    }

    // 4. Drain triggers/ inbox even when no cron jobs were due, unless already cancelled.
    if !cancel.as_ref().is_some_and(CancelSignal::is_cancelled) {
        match process_triggers(TriggerProcessContext {
            triggers_dir: &tp.triggers_dir,
            runs_dir: &tp.runs_dir,
            now_secs,
            now_system: now_sys,
            run_timeout,
            subprocess: Arc::clone(&sub_fn),
            notifier: Some(Arc::clone(&notifier)),
            webhook: webhook.clone(),
            speaker: speaker.clone(),
            cancel: cancel.clone(),
        })
        .await
        {
            Ok(dispatched) => res.triggers_dispatched = dispatched,
            Err(err) => eprintln!("routines: triggers: {err}"),
        }
    }

    // 5. Run GC while still holding tick.lock (skipped if already cancelled).
    if !cancel.as_ref().is_some_and(CancelSignal::is_cancelled) {
        let runs_dir_gc = tp.runs_dir.clone();
        let malformed_dir_gc = tp.triggers_dir.join(".malformed");
        let gc_res = tokio::task::spawn_blocking(move || {
            let mut removed = 0usize;
            match gc_runs(
                &runs_dir_gc,
                GcOptions {
                    now: Some(now_sys),
                    ..GcOptions::default()
                },
            ) {
                Ok(rep) => {
                    removed += rep.removed;
                    for err in rep.errors {
                        eprintln!("routines: gc runs: {err}");
                    }
                }
                Err(err) => eprintln!("routines: gc runs: {err}"),
            }
            match gc_malformed_triggers(
                &malformed_dir_gc,
                GcOptions {
                    now: Some(now_sys),
                    ..GcOptions::default()
                },
            ) {
                Ok(rep) => {
                    removed += rep.removed;
                    for err in rep.errors {
                        eprintln!("routines: gc malformed: {err}");
                    }
                }
                Err(err) => eprintln!("routines: gc malformed: {err}"),
            }
            removed
        })
        .await;
        if let Ok(removed) = gc_res {
            res.gc_removed = removed;
        }
    }

    // 6. Release tick.lock explicitly before returning.
    let _ = tick_lock.unlock();
    let _ = &tp.cron_dir;

    if cancel.as_ref().is_some_and(CancelSignal::is_cancelled) {
        return Err(RoutineError::Cancelled { partial: res });
    }
    Ok(res)
}

/// Fires one named job immediately bypassing `tick.lock` while respecting its per-job lock.
pub async fn run_one(
    store: Arc<Store>,
    name: &str,
    opts: TickOptions,
    cancel: Option<CancelSignal>,
) -> Result<RunOneOutcome, RoutineError> {
    match run_one_detailed(store, name, opts, cancel).await? {
        DetailedRunOutcome::SkippedLockHeld => Ok(RunOneOutcome::SkippedLockHeld),
        DetailedRunOutcome::Ran { run_id, status, .. } => Ok(RunOneOutcome::Ran { run_id, status }),
    }
}

#[derive(Debug)]
pub enum DetailedRunOutcome {
    SkippedLockHeld,
    Ran {
        run_id: String,
        status: Status,
        error: String,
        deleted: bool,
    },
}

enum Launch {
    Manual(String),
    Due(Box<Job>),
}

impl Launch {
    fn name(&self) -> &str {
        match self {
            Self::Manual(name) => name,
            Self::Due(job) => &job.name,
        }
    }
}

/// Returns this invocation's result without racing a second read of the store.
pub async fn run_one_detailed(
    store: Arc<Store>,
    name: &str,
    opts: TickOptions,
    cancel: Option<CancelSignal>,
) -> Result<DetailedRunOutcome, RoutineError> {
    validate_name(name)?;
    if cancel.as_ref().is_some_and(CancelSignal::is_cancelled) {
        return Err(RoutineError::Cancelled {
            partial: TickResult::default(),
        });
    }
    // Missing jobs must not create lock files or require a resolvable home.
    // Re-read the actual job under its lock before executing.
    if !snapshot(&store, cancel.as_ref())
        .await?
        .iter()
        .any(|job| job.name == name)
    {
        return Err(RoutineError::JobNotFound(name.to_owned()));
    }
    let tp = resolve_tick_paths(&opts)?;
    let (now_secs, _) = resolve_now(&opts);
    let sub_fn = resolve_subprocess(&opts, tp.env_path);
    let run_timeout = resolve_timeout(&opts);
    let notifier = resolve_notifier(&opts);

    run_job_locked(
        store,
        tp.runs_dir,
        Launch::Manual(name.into()),
        now_secs,
        run_timeout,
        sub_fn,
        notifier,
        opts.webhook,
        opts.speaker,
        cancel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_job_locked(
    store: Arc<Store>,
    runs_dir: PathBuf,
    launch: Launch,
    ran_at: i64,
    timeout: Duration,
    sub_fn: SubprocessFn,
    notifier: Notifier,
    webhook: Option<WebhookDispatcher>,
    speaker: Option<SpeakerDispatcher>,
    cancel: Option<CancelSignal>,
) -> Result<DetailedRunOutcome, RoutineError> {
    let name = launch.name();
    let lock_path = runs_dir.join(format!("{name}.lock"));
    let Some(_job_lock) = tokio::task::spawn_blocking(move || FileLock::try_lock(&lock_path))
        .await
        .map_err(|e| RoutineError::Other(format!("routines: per-job lock {name}: {e}")))??
    else {
        return Ok(DetailedRunOutcome::SkippedLockHeld);
    };
    let current = snapshot(&store, cancel.as_ref())
        .await?
        .into_iter()
        .find(|j| j.name == name);
    if cancel.as_ref().is_some_and(CancelSignal::is_cancelled) {
        return Err(RoutineError::Cancelled {
            partial: TickResult::default(),
        });
    }
    if let Launch::Due(expected) = &launch
        && current.as_ref() != Some(expected.as_ref())
    {
        // A manual run or an edit won the race between scan and lock acquisition.
        return Ok(DetailedRunOutcome::SkippedLockHeld);
    }
    let job = current.ok_or_else(|| RoutineError::JobNotFound(name.into()))?;
    let run_id = new_run_id(ran_at);

    // 1. Build subprocess spec. Failure still calls mark_run.
    let built = sub_fn(&job, &run_id);
    if cancel.as_ref().is_some_and(CancelSignal::is_cancelled) {
        return Err(RoutineError::Cancelled {
            partial: TickResult::default(),
        });
    }
    let spec = match built {
        Ok(spec) => spec,
        Err(err) => {
            let msg = format!("subprocess build failed: {err}");
            return Ok(settle(store, job, run_id, Status::Failed, msg, ran_at).await);
        }
    };

    // 2. Create RunRecorder. Failure still calls mark_run.
    let argv = format_command_argv(&spec);
    let runs_dir_c = runs_dir.clone();
    let run_id_c = run_id.clone();
    let job_name_c = job.name.clone();
    let proj_c = job.project_root.clone();
    let yolo = job.yolo;
    let recorder = match tokio::task::spawn_blocking(move || {
        RunRecorder::create(
            &runs_dir_c,
            &run_id_c,
            &job_name_c,
            &proj_c,
            argv,
            yolo,
            ran_at,
        )
    })
    .await
    {
        Ok(Ok(rec)) => Arc::new(rec),
        _ if cancel.as_ref().is_some_and(CancelSignal::is_cancelled) => {
            return Err(RoutineError::Cancelled {
                partial: TickResult::default(),
            });
        }
        Ok(Err(err)) => {
            let msg = format!("create run record: {err}");
            return Ok(settle(store, job, run_id, Status::Failed, msg, ran_at).await);
        }
        Err(err) => {
            let msg = format!("create run record join: {err}");
            return Ok(settle(store, job, run_id, Status::Failed, msg, ran_at).await);
        }
    };

    // 3. Execute process tree with bounded timeout/cancel/drain/cleanup.
    let outcome = execute_process_tree(spec, Arc::clone(&recorder), timeout, cancel, || true).await;

    let (status, err_msg, note) = match outcome {
        ExecOutcome::NotAdmitted => {
            return Err(RoutineError::Cancelled {
                partial: TickResult::default(),
            });
        }
        ExecOutcome::SpawnFailed(err) => {
            let rec = Arc::clone(&recorder);
            let msg = format!("start: {err}");
            let _ = tokio::task::spawn_blocking(move || {
                let _ = rec.write_failed(-1, 0, &msg);
                let _ = rec.close();
            })
            .await;
            return Ok(settle(store, job, run_id, Status::Failed, err, ran_at).await);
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
                format!("completed in {}s", duration_ms / 1000)
            } else {
                summary
            };
            (Status::Completed, String::new(), body)
        }
        ExecOutcome::Exited {
            code, duration_ms, ..
        } => {
            let msg = format!("exit status {code}");
            let rec = Arc::clone(&recorder);
            let msg_c = msg.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = rec.write_failed(code, duration_ms, &msg_c);
                let _ = rec.close();
            })
            .await;
            (Status::Failed, msg.clone(), msg)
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
                "timeout".to_owned(),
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
            (
                Status::Killed,
                "canceled".to_owned(),
                "canceled mid-run".to_owned(),
            )
        }
        ExecOutcome::RuntimeError {
            message,
            duration_ms,
        } => {
            let rec = Arc::clone(&recorder);
            let msg_c = message.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = rec.write_failed(-1, duration_ms, &msg_c);
                let _ = rec.close();
            })
            .await;
            (Status::Failed, message.clone(), message)
        }
    };

    // 4. Commit store.mark_run BEFORE dispatching notifications.
    let title = format!("arbitrate cron: {} ({})", job.name, status.as_str());
    let notify_enabled = should_notify(job.notify, status);
    let outcome = settle(store, job, run_id, status, err_msg, ran_at).await;

    // Dispatch only after attempting to commit the run.
    let event = format!("cron.{}", status.as_str());
    dispatch_terminal_notifications(
        Some(notifier),
        notify_enabled,
        webhook,
        speaker,
        event,
        title,
        note,
    )
    .await;

    Ok(outcome)
}

async fn settle(
    store: Arc<Store>,
    job: Job,
    run_id: String,
    status: Status,
    error: String,
    ran_at: i64,
) -> DetailedRunOutcome {
    let name = job.name.clone();
    let id = run_id.clone();
    let reason = error.clone();
    let deleted = match tokio::task::spawn_blocking(move || {
        store.mark_current(&job.name, Some(&job), &id, status, &reason, ran_at)
    })
    .await
    {
        Ok(Ok(MarkRunOutcome::Deleted)) => true,
        Ok(Ok(MarkRunOutcome::Updated(_))) => false,
        Ok(Err(err)) => {
            eprintln!("routines: mark_run {name}: {err}");
            false
        }
        Err(err) => {
            eprintln!("routines: mark_run {name} join: {err}");
            false
        }
    };
    DetailedRunOutcome::Ran {
        run_id,
        status,
        error,
        deleted,
    }
}

pub(crate) fn format_command_argv(spec: &SpawnSpec) -> Vec<String> {
    let mut argv = Vec::with_capacity(1 + spec.args.len());
    argv.push(spec.program.to_string_lossy().into_owned());
    argv.extend(spec.args.iter().cloned());
    argv
}

enum StreamChunk {
    Stdout(String),
    Stderr(String),
}

struct Utf8ChunkBuffer {
    pending: Vec<u8>,
}

impl Utf8ChunkBuffer {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    fn push(&mut self, bytes: &[u8]) -> String {
        if bytes.is_empty() {
            return String::new();
        }
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(valid) => {
                    out.push_str(valid);
                    self.pending.clear();
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        out.push_str(
                            std::str::from_utf8(&self.pending[..valid_up_to])
                                .expect("validated utf-8 prefix"),
                        );
                    }
                    match err.error_len() {
                        Some(bad_len) => {
                            out.push('\u{FFFD}');
                            self.pending.drain(..valid_up_to + bad_len);
                        }
                        None => {
                            self.pending.drain(..valid_up_to);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        let s = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        s
    }
}

struct SummaryBuf {
    text: String,
    truncated: bool,
}

impl SummaryBuf {
    fn new() -> Self {
        Self {
            text: String::new(),
            truncated: false,
        }
    }

    fn push(&mut self, text: &str) {
        if self.truncated || self.text.len() >= SUMMARY_HEAD_BYTES || text.is_empty() {
            return;
        }
        let remaining = SUMMARY_HEAD_BYTES - self.text.len();
        if text.len() <= remaining {
            self.text.push_str(text);
        } else {
            let cut = floor_char_boundary(text, remaining);
            self.text.push_str(&text[..cut]);
            self.truncated = true;
        }
    }
}

fn valid_launch(spec: &SpawnSpec) -> bool {
    let valid_path = |p: &Path| !p.as_os_str().as_encoded_bytes().contains(&0);
    let valid_env = |(key, value): &(String, String)| {
        !key.is_empty() && !key.contains(['=', '\0']) && !value.contains('\0')
    };
    valid_path(&spec.program)
        && spec.cwd.as_deref().is_none_or(valid_path)
        && spec.args.iter().all(|arg| !arg.contains('\0'))
        && spec
            .env
            .as_ref()
            .is_none_or(|env| env.iter().all(valid_env))
}

async fn cleanup_tree(tree: &mut ProcessTree) -> Result<(), String> {
    tokio::time::timeout(CLEANUP_BUDGET, tree.terminate_and_verify_reap())
        .await
        .map_err(|_| format!("process cleanup exceeded {CLEANUP_BUDGET:?}"))?
}

async fn cancelled(cancel: Option<&CancelSignal>) {
    match cancel {
        Some(signal) => signal.cancelled().await,
        None => pending().await,
    }
}

/// Shared cross-platform process-tree executor mirroring `bgjob::capture`:
/// - NUL-byte launch validation
/// - `SpawnError { uncleaned }` bounded rollback cleanup
/// - `tokio::select! { biased; ... }` prioritizing cancel & timeout while concurrently draining pipes
/// - Stateful cross-chunk UTF-8 decoding + 1024B UTF-8 summary accumulation
/// - Non-blocking channel to `spawn_blocking` `RunRecorder` writer
/// - Bounded `CLEANUP_BUDGET` + `POST_KILL_PIPE_DRAIN_GRACE` join on exit/kill
pub(crate) async fn execute_process_tree(
    spec: SpawnSpec,
    recorder: Arc<RunRecorder>,
    timeout: Duration,
    cancel: Option<CancelSignal>,
    admit: impl FnOnce() -> bool,
) -> ExecOutcome {
    // Creating the header is blocking I/O. Cancellation can arrive while
    // awaiting it. Until admission the task is still pending, never killed.
    if cancel.as_ref().is_some_and(CancelSignal::is_cancelled) || !admit() {
        match tokio::task::spawn_blocking(move || {
            recorder.close()?;
            std::fs::remove_file(recorder.path())
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => eprintln!("routines: discard unstarted run: {err}"),
            Err(err) => eprintln!("routines: discard unstarted run join: {err}"),
        }
        return ExecOutcome::NotAdmitted;
    }
    if !valid_launch(&spec) {
        return ExecOutcome::SpawnFailed("invalid process argument or environment variable".into());
    }

    let started = Instant::now();
    let mut tree = match ProcessTree::spawn(&spec) {
        Ok(tree) => tree,
        Err(error) => {
            if let Some(mut uncleaned) = error.uncleaned
                && let Err(err) = cleanup_tree(&mut uncleaned).await
            {
                eprintln!("routines: failed launch cleanup: {err}");
            }
            return ExecOutcome::SpawnFailed(error.message);
        }
    };

    let tree_stdout = tree.take_stdout();
    let tree_stderr = tree.take_stderr();

    let (tx, mut rx) = mpsc::unbounded_channel::<StreamChunk>();
    let rec_writer = Arc::clone(&recorder);
    let writer_handle = tokio::task::spawn_blocking(move || {
        while let Some(chunk) = rx.blocking_recv() {
            match chunk {
                StreamChunk::Stdout(text) => {
                    let _ = rec_writer.write_stdout(&text);
                }
                StreamChunk::Stderr(text) => {
                    let _ = rec_writer.write_stderr(&text);
                }
            }
        }
    });

    let summary_buf = Arc::new(Mutex::new(SummaryBuf::new()));
    let stdout_utf8 = Arc::new(Mutex::new(Utf8ChunkBuffer::new()));
    let stderr_utf8 = Arc::new(Mutex::new(Utf8ChunkBuffer::new()));

    let deadline = tokio::time::sleep(timeout);
    let mut deadline = pin!(deadline);

    enum RawStatus {
        Exited(i32),
        TimedOut,
        Cancelled,
        Failed(String),
    }

    let raw_status = {
        let tx_out = tx.clone();
        let tx_err = tx.clone();
        let sum_out = Arc::clone(&summary_buf);
        let buf_out = Arc::clone(&stdout_utf8);
        let buf_err = Arc::clone(&stderr_utf8);

        let drain = async {
            tokio::try_join!(
                drain_pipe(tree_stdout, |bytes| {
                    let text = buf_out
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(bytes);
                    if !text.is_empty() {
                        sum_out
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(&text);
                        let _ = tx_out.send(StreamChunk::Stdout(text));
                    }
                }),
                drain_pipe(tree_stderr, |bytes| {
                    let text = buf_err
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(bytes);
                    if !text.is_empty() {
                        let _ = tx_err.send(StreamChunk::Stderr(text));
                    }
                }),
            )
            .map(|_| ())
        };
        let mut drain = pin!(drain);
        let mut drained = false;

        let status = tokio::select! {
            biased;
            _ = cancelled(cancel.as_ref()) => RawStatus::Cancelled,
            _ = &mut deadline => RawStatus::TimedOut,
            status = async {
                let mut leader = pin!(tree.wait_leader_exit());
                let result = tokio::select! {
                    result = &mut leader => result,
                    result = &mut drain => {
                        drained = true;
                        if let Err(err) = result {
                            return RawStatus::Failed(format!("read process output: {err}"));
                        }
                        leader.await
                    }
                };
                if !drained
                    && let Ok(result) =
                        tokio::time::timeout(POST_KILL_PIPE_DRAIN_GRACE, &mut drain).await
                {
                    drained = true;
                    if let Err(err) = result {
                        return RawStatus::Failed(format!("read process output: {err}"));
                    }
                }
                match result {
                    Ok(code) => RawStatus::Exited(code),
                    Err(err) => RawStatus::Failed(err.to_string()),
                }
            } => status,
        };

        // The scheduled CLI owns additional Unix process groups for its tools.
        // Let its signal handler cancel and reap those before the hard fallback.
        #[cfg(unix)]
        if matches!(status, RawStatus::Cancelled | RawStatus::TimedOut)
            && std::env::current_exe().is_ok_and(|exe| exe == spec.program)
        {
            if let Err(err) = tree.request_leader_shutdown() {
                eprintln!("routines: request child shutdown: {err}");
            } else {
                let mut stopping = pin!(tokio::time::timeout(
                    CLEANUP_BUDGET,
                    tree.wait_leader_exit()
                ));
                let result = tokio::select! {
                    result = &mut stopping => result,
                    _ = &mut drain, if !drained => {
                        drained = true;
                        stopping.await
                    }
                };
                match result {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => eprintln!("routines: wait for child shutdown: {err}"),
                    Err(_) => {
                        eprintln!("routines: child shutdown timed out, forcing group cleanup")
                    }
                }
            }
        }
        let (cleanup, ()) = tokio::join!(cleanup_tree(&mut tree), async {
            if !drained {
                let _ = tokio::time::timeout(POST_KILL_PIPE_DRAIN_GRACE, drain).await;
            }
        });
        if let Err(err) = cleanup {
            eprintln!("routines: process group cleanup: {err}");
        }

        status
    };

    // Flush any remaining incomplete UTF-8 bytes at EOF so nothing is silently dropped.
    let tail_out = stdout_utf8
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .finish();
    if !tail_out.is_empty() {
        summary_buf
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(&tail_out);
        let _ = tx.send(StreamChunk::Stdout(tail_out));
    }
    let tail_err = stderr_utf8
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .finish();
    if !tail_err.is_empty() {
        let _ = tx.send(StreamChunk::Stderr(tail_err));
    }
    drop(tx);
    let _ = writer_handle.await;

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let summary = summary_buf
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .text
        .trim_end_matches(['\r', '\n'])
        .to_owned();

    match raw_status {
        RawStatus::Exited(code) => ExecOutcome::Exited {
            code,
            duration_ms,
            summary,
        },
        RawStatus::TimedOut => ExecOutcome::TimedOut { duration_ms },
        RawStatus::Cancelled => ExecOutcome::Cancelled { duration_ms },
        RawStatus::Failed(message) => ExecOutcome::RuntimeError {
            message,
            duration_ms,
        },
    }
}

async fn drain_pipe(pipe: Option<PipeReader>, capture: impl FnMut(&[u8])) -> io::Result<()> {
    if let Some(pipe) = pipe {
        pipe.consume(capture).await?;
    }
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn cancellation_after_record_creation_discards_header_before_admission() {
    let id = new_run_id(1);
    let dir = std::env::temp_dir().join(format!("arbitrate-unstarted-{id}"));
    let recorder = RunRecorder::create(&dir, &id, "one-shot", "", vec![], false, 1).unwrap();
    assert!(recorder.path().is_file());
    let (stop, signal) = crate::cancel::CancelSource::new();
    stop.cancel();
    let spec = SpawnSpec {
        program: dir.join("never-executed"),
        args: vec![],
        cwd: None,
        env: None,
    };
    let outcome = execute_process_tree(
        spec,
        Arc::new(recorder),
        DEFAULT_RUN_TIMEOUT,
        Some(signal),
        || panic!("cancelled trigger must not be consumed"),
    )
    .await;
    assert!(matches!(outcome, ExecOutcome::NotAdmitted));
    std::fs::remove_dir(dir).expect("the unstarted run must not leave a header");
}
