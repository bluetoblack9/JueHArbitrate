use std::fs::FileTimes;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use arbitrate_tools::bgjob::SpawnSpec;
use arbitrate_tools::cancel::CancelSource;
use arbitrate_tools::routines::RoutineError;
use arbitrate_tools::routines::flock::FileLock;
use arbitrate_tools::routines::job::{Job, NotifyPolicy, Status};
use arbitrate_tools::routines::schedule::Schedule;
use arbitrate_tools::routines::store::{CreateOptions, Store};
use arbitrate_tools::routines::tick::{RunOneOutcome, TickOptions, run_one, tick};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("arbitrate-tick-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_job(name: &str, sched: &str, next_run_at: Option<i64>) -> Job {
    Job {
        name: name.into(),
        schedule: Schedule::parse(sched).unwrap(),
        prompt: "work".into(),
        project_root: String::new(),
        created_at: 1_780_000_000,
        next_run_at,
        last_run_at: None,
        last_run_id: String::new(),
        last_status: Status::Scheduled,
        last_error: String::new(),
        max_runs: 0,
        run_count: 0,
        yolo: false,
        notify: NotifyPolicy::Always,
        autopilot: false,
        goal: false,
    }
}

#[cfg(unix)]
fn cmd_ok(msg: &str) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), format!("printf '%s\\n' '{msg}'")],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn cmd_ok(msg: &str) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("cmd.exe"),
        args: vec!["/C".into(), format!("echo {msg}")],
        cwd: None,
        env: None,
    }
}

#[cfg(unix)]
fn cmd_fail(code: i32) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), format!("echo boom >&2; exit {code}")],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn cmd_fail(code: i32) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("cmd.exe"),
        args: vec!["/C".into(), format!("echo boom 1>&2 & exit /B {code}")],
        cwd: None,
        env: None,
    }
}

#[cfg(unix)]
fn cmd_sleep() -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), "sleep 30".into()],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn cmd_sleep() -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("powershell.exe"),
        args: vec![
            "-NoProfile".into(),
            "-Command".into(),
            "Start-Sleep -Seconds 30".into(),
        ],
        cwd: None,
        env: None,
    }
}

#[cfg(unix)]
fn cmd_big_utf8() -> SpawnSpec {
    // Emits >128 KiB of multi-byte UTF-8 ("你好" repeated) to test concurrent pipe drain + UTF-8 summary boundary.
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".into(),
            "i=0; while [ $i -lt 250 ]; do printf '你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界你好世界\\n'; i=$((i+1)); done".into(),
        ],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn cmd_big_utf8() -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("powershell.exe"),
        args: vec![
            "-NoProfile".into(),
            "-Command".into(),
            "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); $line = '你好世界' * 64; 1..250 | ForEach-Object { [Console]::WriteLine($line) }".into(),
        ],
        cwd: None,
        env: None,
    }
}

#[tokio::test]
async fn tick_due_jobs_notify_webhook_speaker_and_gc_run_when_idle() {
    let dir = TempDir::new().unwrap();
    let cron_dir = dir.path().join("cron");
    let runs_dir = cron_dir.join("runs");
    let now_secs: i64 = 1_780_000_500;
    let now_sys = UNIX_EPOCH + Duration::from_secs(now_secs as u64);

    let store = Arc::new(Store::with_clock(
        cron_dir.join("jobs.jsonl"),
        Arc::new(move || now_secs),
    ));

    // 1. Future job (not due) + old run file + lock file -> GC still runs even with 0 due jobs.
    let future_job = make_job("later", "@hourly", Some(now_secs + 3_600));
    store.create(future_job, CreateOptions::default()).unwrap();
    std::fs::create_dir_all(&runs_dir).unwrap();
    let old_run = runs_dir.join("20200101-000000-0000000000000001.jsonl");
    let f = std::fs::File::create(&old_run).unwrap();
    f.set_times(FileTimes::new().set_modified(now_sys - Duration::from_secs(40 * 86_400)))
        .unwrap();
    std::fs::write(runs_dir.join("later.lock"), b"").unwrap();

    let res = tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_ok("unused")))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    assert!(!res.skipped);
    assert_eq!(res.considered, 1);
    assert_eq!(res.fired, 0);
    assert_eq!(res.gc_removed, 1);
    assert!(!old_run.exists());
    assert!(runs_dir.join("later.lock").exists());

    // 2. Due job with notify=Never -> OS notifier skipped, webhook + speaker STILL fire!
    let mut due_job = make_job("quiet", "@every 5m", Some(now_secs));
    due_job.notify = NotifyPolicy::Never;
    store.create(due_job, CreateOptions::default()).unwrap();

    // 3. Job with next_run_at=None persisted directly on disk -> treated as immediately due.
    let zero_next_line = r#"{"schema_version":1,"name":"zero-next","schedule":"@every 5m","prompt":"work","created_at":1780000000,"max_runs":1,"notify":"always"}"#;
    let mut existing = std::fs::read_to_string(cron_dir.join("jobs.jsonl")).unwrap();
    existing.push_str(zero_next_line);
    existing.push('\n');
    std::fs::write(cron_dir.join("jobs.jsonl"), existing).unwrap();

    let notify_count = Arc::new(AtomicUsize::new(0));
    let hooks = Arc::new(Mutex::new(Vec::<String>::new()));
    let speakers = Arc::new(Mutex::new(Vec::<String>::new()));

    let nc = Arc::clone(&notify_count);
    let hk = Arc::clone(&hooks);
    let sp = Arc::clone(&speakers);

    let res = tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|j, _| Ok(cmd_ok(&format!("ok-{}", j.name))))),
            cron_dir: Some(cron_dir.clone()),
            notifier: Some(Arc::new(move |_, _| {
                nc.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })),
            webhook: Some(Arc::new(move |ev, t, _| {
                hk.lock().unwrap().push(format!("{ev}:{t}"));
            })),
            speaker: Some(Arc::new(move |ev, t, _| {
                sp.lock().unwrap().push(format!("{ev}:{t}"));
            })),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();

    assert_eq!(res.considered, 3);
    assert_eq!(res.fired, 2);
    // quiet has NotifyPolicy::Never, zero-next has NotifyPolicy::Always -> exactly 1 OS notification.
    assert_eq!(notify_count.load(Ordering::SeqCst), 1);
    // Both jobs fired webhook + speaker regardless of NotifyPolicy.
    assert_eq!(hooks.lock().unwrap().len(), 2);
    assert_eq!(speakers.lock().unwrap().len(), 2);

    // quiet updated & next_run advanced; zero-next (max_runs=1) auto-deleted.
    let quiet_after = store.get("quiet").unwrap();
    assert_eq!(quiet_after.run_count, 1);
    assert_eq!(quiet_after.last_status, Status::Completed);
    assert_eq!(quiet_after.next_run_at, Some(now_secs + 300));
    assert!(matches!(
        store.get("zero-next"),
        Err(RoutineError::JobNotFound(_))
    ));
}

#[tokio::test]
async fn tick_locks_skip_and_run_one_bypasses_tick_lock() {
    let dir = TempDir::new().unwrap();
    let cron_dir = dir.path().join("cron");
    let runs_dir = cron_dir.join("runs");
    let now_secs: i64 = 1_780_000_500;
    let now_sys = UNIX_EPOCH + Duration::from_secs(now_secs as u64);

    let store = Arc::new(Store::with_clock(
        cron_dir.join("jobs.jsonl"),
        Arc::new(move || now_secs),
    ));
    let mut j = make_job("guarded", "@every 5m", Some(now_secs));
    j.max_runs = 1;
    store.create(j, CreateOptions::default()).unwrap();

    // Hold tick.lock -> tick skips silently.
    let tick_lock = FileLock::try_lock(&cron_dir.join("tick.lock"))
        .unwrap()
        .unwrap();
    let res = tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_ok("hi")))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    assert!(res.skipped);
    assert_eq!(store.get("guarded").unwrap().run_count, 0);

    // run_one bypasses tick.lock, but if per-job lock is held it returns SkippedLockHeld without mark_run!
    let job_lock = FileLock::try_lock(&runs_dir.join("guarded.lock"))
        .unwrap()
        .unwrap();
    let out = run_one(
        Arc::clone(&store),
        "guarded",
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_ok("hi")))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(out, RunOneOutcome::SkippedLockHeld);
    assert_eq!(store.get("guarded").unwrap().run_count, 0);

    // Release per-job lock (keeping tick.lock held!) -> run_one succeeds and deletes max_runs=1 job.
    job_lock.unlock().unwrap();
    let out = run_one(
        Arc::clone(&store),
        "guarded",
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_ok("manual")))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        out,
        RunOneOutcome::Ran {
            status: Status::Completed,
            ..
        }
    ));
    assert!(matches!(
        store.get("guarded"),
        Err(RoutineError::JobNotFound(_))
    ));
    assert!(matches!(
        run_one(Arc::clone(&store), "missing", TickOptions::default(), None).await,
        Err(RoutineError::JobNotFound(_))
    ));
    tick_lock.unlock().unwrap();
}

#[tokio::test]
async fn tick_failure_timeout_cancel_and_large_utf8_output() {
    let dir = TempDir::new().unwrap();
    let cron_dir = dir.path().join("cron");
    let now_secs: i64 = 1_780_000_500;
    let now_sys = UNIX_EPOCH + Duration::from_secs(now_secs as u64);

    let store = Arc::new(Store::with_clock(
        cron_dir.join("jobs.jsonl"),
        Arc::new(move || now_secs),
    ));

    // 1. Subprocess build failure still calls mark_run and deletes max_runs=1.
    let mut build_fail = make_job("buildfail", "@every 5m", Some(now_secs));
    build_fail.max_runs = 1;
    store.create(build_fail, CreateOptions::default()).unwrap();
    tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Err("bad spec".into()))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        store.get("buildfail"),
        Err(RoutineError::JobNotFound(_))
    ));

    // 1b. Spawn failure (invalid NUL arg) also calls mark_run and deletes max_runs=1.
    let mut spawn_fail = make_job("spawnfail", "@every 5m", Some(now_secs));
    spawn_fail.max_runs = 1;
    store.create(spawn_fail, CreateOptions::default()).unwrap();
    tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| {
                Ok(SpawnSpec {
                    program: PathBuf::from("nonexistent"),
                    args: vec!["bad\0arg".into()],
                    cwd: None,
                    env: None,
                })
            })),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        store.get("spawnfail"),
        Err(RoutineError::JobNotFound(_))
    ));

    // 1c. Multiple due jobs run in parallel and update Store race-free.
    for i in 0..4 {
        store
            .create(
                make_job(&format!("par-{i}"), "@every 5m", Some(now_secs)),
                CreateOptions::default(),
            )
            .unwrap();
    }
    let par_res = tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|j, _| Ok(cmd_ok(&j.name)))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(par_res.fired, 4);
    for i in 0..4 {
        let j = store.get(&format!("par-{i}")).unwrap();
        assert_eq!(j.run_count, 1);
        assert_eq!(j.last_status, Status::Completed);
        store.delete(&format!("par-{i}")).unwrap();
    }

    // 2. Non-zero exit -> Failed.
    store
        .create(
            make_job("failjob", "@every 5m", Some(now_secs)),
            CreateOptions::default(),
        )
        .unwrap();
    tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_fail(7)))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    let fj = store.get("failjob").unwrap();
    assert_eq!(fj.last_status, Status::Failed);
    assert!(!fj.last_error.is_empty());

    // 3. Timeout kills process tree -> Status::Killed + error "timeout".
    store
        .create(
            make_job("slowjob", "@every 5m", Some(now_secs)),
            CreateOptions::default(),
        )
        .unwrap();
    tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_sleep()))),
            run_timeout: Some(Duration::from_millis(200)),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    let sj = store.get("slowjob").unwrap();
    assert_eq!(sj.last_status, Status::Killed);
    assert_eq!(sj.last_error, "timeout");

    // 4. Parent cancel kills running job, skips new triggers, and returns Err(Cancelled { partial }).
    let triggers_dir = cron_dir.join("triggers");
    std::fs::create_dir_all(&triggers_dir).unwrap();
    let trig_path = triggers_dir.join("after-cancel.json");
    std::fs::write(
        &trig_path,
        r#"{"trigger_id":"t1","prompt":"should not run"}"#,
    )
    .unwrap();
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&trig_path)
        .unwrap();
    f.set_times(FileTimes::new().set_modified(now_sys - Duration::from_secs(10)))
        .unwrap();

    store
        .create(
            make_job("canceljob", "@every 5m", Some(now_secs)),
            CreateOptions::default(),
        )
        .unwrap();
    let (cancel_src, cancel_sig) = CancelSource::new();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        cancel_src.cancel();
    });
    let err = tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_sleep()))),
            run_timeout: Some(Duration::from_secs(30)),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        Some(cancel_sig),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        RoutineError::Cancelled { partial } if partial.triggers_dispatched == 0
    ));
    assert_eq!(store.get("canceljob").unwrap().last_status, Status::Killed);
    assert_eq!(store.get("canceljob").unwrap().last_error, "canceled");
    // Trigger was NOT dispatched after cancel.
    assert!(trig_path.exists());

    // 5. Large multi-byte UTF-8 stdout (>128 KiB) drains concurrently without deadlock and summarizes cleanly.
    store
        .create(
            make_job("bigout", "@every 5m", Some(now_secs)),
            CreateOptions::default(),
        )
        .unwrap();
    let out = run_one(
        Arc::clone(&store),
        "bigout",
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_big_utf8()))),
            run_timeout: Some(Duration::from_secs(15)),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    let RunOneOutcome::Ran { run_id, status } = out else {
        panic!("expected Ran");
    };
    assert_eq!(status, Status::Completed);
    let rec_text =
        std::fs::read_to_string(cron_dir.join("runs").join(format!("{run_id}.jsonl"))).unwrap();
    let last_line: serde_json::Value =
        serde_json::from_str(rec_text.lines().last().unwrap()).unwrap();
    assert_eq!(last_line["event"], "completed");
    let summary = last_line["summary"].as_str().unwrap();
    assert!(!summary.is_empty());
    assert!(summary.len() <= 1024);
    assert!(summary.starts_with("你好世界"));
}
