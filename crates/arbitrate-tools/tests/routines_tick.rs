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

#[tokio::test]
async fn cancel_after_build_preserves_manual_oneshot_and_trigger() {
    for trigger in [false, true] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let store = Arc::new(Store::new(root.join("jobs.jsonl")));
        let path = root.join("triggers/pending.json");
        if trigger {
            std::fs::create_dir(root.join("triggers")).unwrap();
            std::fs::write(&path, r#"{"trigger_id":"pending","prompt":"check"}"#).unwrap();
        } else {
            let mut job = make_job("once", "@hourly", Some(1));
            job.max_runs = 1;
            store.create(job, CreateOptions::default()).unwrap();
        }
        let (stop, signal) = CancelSource::new();
        let notices = Arc::new(AtomicUsize::new(0));
        let n = notices.clone();
        let options = TickOptions {
            clock: Some(Arc::new(|| {
                (
                    2_000_000_000,
                    UNIX_EPOCH + Duration::from_secs(2_000_000_000),
                )
            })),
            cron_dir: Some(root.to_owned()),
            subprocess: Some(Arc::new(move |_, _| {
                stop.cancel();
                Ok(cmd_ok("never"))
            })),
            notifier: Some(Arc::new(move |_, _| {
                n.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })),
            ..Default::default()
        };
        if trigger {
            let result = tick(store.clone(), options, Some(signal)).await;
            assert!(
                matches!(result, Err(RoutineError::Cancelled { partial }) if partial.triggers_dispatched == 0)
            );
            assert!(path.exists());
        } else {
            let result = run_one(store.clone(), "once", options, Some(signal)).await;
            assert!(
                matches!(result, Err(RoutineError::Cancelled { .. })),
                "{result:?}"
            );
            assert_eq!(store.get("once").unwrap().run_count, 0);
        }
        assert_eq!(notices.load(Ordering::SeqCst), 0);
        if root.join("runs").exists() {
            assert!(
                std::fs::read_dir(root.join("runs")).unwrap().all(|e| e
                    .unwrap()
                    .path()
                    .extension()
                    .unwrap()
                    == "lock")
            );
        }
    }
}

#[tokio::test]
async fn manual_completion_after_scan_invalidates_the_pending_launch() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::new(dir.path().join("jobs.jsonl")));
    let mut job = make_job("once", "@daily", Some(1));
    job.max_runs = 1;
    store.create(job, CreateOptions::default()).unwrap();
    let manual = store.clone();
    let launches = Arc::new(AtomicUsize::new(0));
    let count = launches.clone();
    // The tick samples its clock after taking the due-list snapshot. At
    // this exact boundary let a competing manual run commit and unlock.
    let options = TickOptions {
        cron_dir: Some(dir.path().to_owned()),
        clock: Some(Arc::new(move || {
            manual
                .mark_run("once", "manual", Status::Completed, "", 100)
                .unwrap();
            (100, UNIX_EPOCH + Duration::from_secs(100))
        })),
        subprocess: Some(Arc::new(move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            Err("stale dispatch".into())
        })),
        ..Default::default()
    };
    let result = tick(store.clone(), options, None).await.unwrap();
    assert_eq!(result.considered, 1);
    assert_eq!(launches.load(Ordering::SeqCst), 0);
    assert!(store.list().unwrap().is_empty());
}

#[tokio::test]
async fn changed_definition_is_not_charged_for_previous_run() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::new(dir.path().join("jobs.jsonl")));
    store
        .create(
            make_job("once", "@daily", Some(1)),
            CreateOptions::default(),
        )
        .unwrap();
    let other = store.clone();
    let opts = TickOptions {
        cron_dir: Some(dir.path().to_owned()),
        subprocess: Some(Arc::new(move |old, _| {
            let mut new = old.clone();
            new.prompt = "new task".into();
            new.max_runs = 1;
            other.create(new, CreateOptions { force: true }).unwrap();
            Err("simulated build error".into())
        })),
        ..Default::default()
    };
    let outcome = run_one(store.clone(), "once", opts, None).await.unwrap();
    assert!(matches!(
        outcome,
        RunOneOutcome::Ran {
            status: Status::Failed,
            ..
        }
    ));
    let updated = store.get("once").unwrap();
    assert_eq!(updated.prompt, "new task");
    assert_eq!(updated.run_count, 0);
}

#[tokio::test]
async fn unsafe_lock_path_is_not_a_busy_job() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::new(dir.path().join("jobs.jsonl")));
    store
        .create(make_job("bad", "@daily", Some(1)), CreateOptions::default())
        .unwrap();
    std::fs::create_dir_all(dir.path().join("runs/bad.lock")).unwrap();
    let opts = TickOptions {
        cron_dir: Some(dir.path().to_owned()),
        ..Default::default()
    };
    assert!(run_one(store.clone(), "bad", opts, None).await.is_err());
    assert_eq!(store.get("bad").unwrap().run_count, 0);
}

#[tokio::test]
async fn cancelling_before_launch_does_not_wait_for_a_contended_store() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::new(dir.path().join("jobs.jsonl")));
    store
        .create(make_job("job", "@daily", Some(1)), CreateOptions::default())
        .unwrap();
    let lock = FileLock::try_lock(&dir.path().join("jobs.jsonl.lock"))
        .unwrap()
        .unwrap();
    let opts = TickOptions {
        cron_dir: Some(dir.path().to_owned()),
        ..Default::default()
    };
    for manual in [false, true] {
        let (source, signal) = CancelSource::new();
        let task = async {
            if manual {
                run_one(store.clone(), "job", opts.clone(), Some(signal))
                    .await
                    .map(drop)
            } else {
                tick(store.clone(), opts.clone(), Some(signal))
                    .await
                    .map(drop)
            }
        };
        tokio::pin!(task);
        tokio::select! {
            biased;
            result=&mut task => panic!("lock bypassed: {result:?}"),
            _=std::future::ready(())=>source.cancel(),
        }
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("cancel while waiting for jobs lock");
        assert!(matches!(result, Err(RoutineError::Cancelled { .. })));
        assert!(
            FileLock::try_lock(&dir.path().join("tick.lock"))
                .unwrap()
                .is_some()
        );
    }
    drop(lock);
    assert_eq!(store.get("job").unwrap().run_count, 0);
}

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
fn cmd_sleep_with_ready_marker(marker: &Path) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".into(),
            "printf ok > \"$1\"; sleep 30".into(),
            "sh".into(),
            marker.to_string_lossy().into_owned(),
        ],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn cmd_sleep_with_ready_marker(marker: &Path) -> SpawnSpec {
    let file_name = marker
        .file_name()
        .expect("ready marker must have a file name")
        .to_string_lossy();
    SpawnSpec {
        program: PathBuf::from("cmd.exe"),
        args: vec![
            "/C".into(),
            format!("echo ok>{file_name} & ping -n 30 127.0.0.1 >nul"),
        ],
        cwd: marker.parent().map(Path::to_path_buf),
        env: None,
    }
}

#[cfg(unix)]
fn cmd_sleep_with_child() -> SpawnSpec {
    // Spawns a background child holding stdout open to verify process-tree kill & bounded drain.
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), "(sleep 30) & wait".into()],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn cmd_sleep_with_child() -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("cmd.exe"),
        args: vec!["/C".into(), "ping -n 30 127.0.0.1 >nul".into()],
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
    // Write raw UTF-8 bytes directly to stdout stream (avoids SetConsoleOutputCP failure under CREATE_NO_WINDOW).
    SpawnSpec {
        program: PathBuf::from("powershell.exe"),
        args: vec![
            "-NoProfile".into(),
            "-Command".into(),
            "$s=[Console]::OpenStandardOutput(); $b=[Text.Encoding]::UTF8.GetBytes(('你好世界'*32)+[char]10); 1..250|ForEach-Object{$s.Write($b,0,$b.Length)}; $s.Flush()".into(),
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
                Box::pin(async {})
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

    // 2. Non-zero exit -> Failed + webhook/speaker fire cron.failed AFTER store.mark_run commits.
    let mut fj_def = make_job("failjob", "@every 5m", Some(now_secs));
    fj_def.notify = NotifyPolicy::Never;
    store.create(fj_def, CreateOptions::default()).unwrap();
    let fail_hooks = Arc::new(Mutex::new(Vec::<String>::new()));
    let fh_w = Arc::clone(&fail_hooks);
    let fh_s = Arc::clone(&fail_hooks);
    let store_check = Arc::clone(&store);
    tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_fail(7)))),
            cron_dir: Some(cron_dir.clone()),
            webhook: Some(Arc::new(move |ev, _, _| {
                // Verify mark_run already committed before notifications fire.
                let committed = store_check.get("failjob").unwrap();
                assert_eq!(committed.last_status, Status::Failed);
                assert_eq!(committed.run_count, 1);
                fh_w.lock().unwrap().push(format!("webhook:{ev}"));
                Box::pin(async {})
            })),
            speaker: Some(Arc::new(move |ev, _, _| {
                fh_s.lock().unwrap().push(format!("speaker:{ev}"));
            })),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    let fj = store.get("failjob").unwrap();
    assert_eq!(fj.last_status, Status::Failed);
    assert!(!fj.last_error.is_empty());
    assert_eq!(
        fail_hooks.lock().unwrap().as_slice(),
        ["webhook:cron.failed", "speaker:cron.failed"]
    );

    // 3. Timeout kills process tree (including child holding pipe) within bounded time -> Status::Killed + "timeout".
    store
        .create(
            make_job("slowjob", "@every 5m", Some(now_secs)),
            CreateOptions::default(),
        )
        .unwrap();
    let kill_hooks = Arc::new(Mutex::new(Vec::<String>::new()));
    let kh_w = Arc::clone(&kill_hooks);
    let kh_s = Arc::clone(&kill_hooks);
    let timeout_started = std::time::Instant::now();
    tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_sleep_with_child()))),
            run_timeout: Some(Duration::from_millis(200)),
            cron_dir: Some(cron_dir.clone()),
            webhook: Some(Arc::new(move |ev, _, _| {
                kh_w.lock().unwrap().push(format!("webhook:{ev}"));
                Box::pin(async {})
            })),
            speaker: Some(Arc::new(move |ev, _, _| {
                kh_s.lock().unwrap().push(format!("speaker:{ev}"));
            })),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    assert!(
        timeout_started.elapsed() < Duration::from_secs(10),
        "timeout + bounded cleanup must not hang waiting for 30s child"
    );
    let sj = store.get("slowjob").unwrap();
    assert_eq!(sj.last_status, Status::Killed);
    assert_eq!(sj.last_error, "timeout");
    assert_eq!(
        kill_hooks.lock().unwrap().as_slice(),
        ["webhook:cron.killed", "speaker:cron.killed"]
    );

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
    let ready_marker = dir.path().join("canceljob.ready");
    let marker_for_spawn = ready_marker.clone();
    let marker_for_wait = ready_marker.clone();
    let (cancel_src, cancel_sig) = CancelSource::new();
    tokio::spawn(async move {
        let start = std::time::Instant::now();
        while !marker_for_wait.exists() && start.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancel_src.cancel();
    });
    let err = tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(move |_, _| {
                Ok(cmd_sleep_with_ready_marker(&marker_for_spawn))
            })),
            run_timeout: Some(Duration::from_secs(30)),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        Some(cancel_sig),
    )
    .await
    .unwrap_err();
    assert!(
        ready_marker.exists(),
        "child must signal ready marker before cancellation"
    );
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
    assert!(!summary.contains('\u{FFFD}'));

    // Reconstruct full stdout stream across all 8 KiB chunks and verify zero UTF-8 corruption.
    let mut full_stdout = String::new();
    for line in rec_text.lines().skip(1) {
        let ev: serde_json::Value = serde_json::from_str(line).unwrap();
        if ev["event"] == "stdout" {
            full_stdout.push_str(ev["data"].as_str().unwrap());
        }
    }
    assert!(
        full_stdout.len() >= 90_000,
        "expected >90 KiB multi-chunk UTF-8 stream, got {} bytes",
        full_stdout.len()
    );
    assert!(
        !full_stdout.contains('\u{FFFD}'),
        "cross-chunk UTF-8 decoding must not corrupt multi-byte characters"
    );
    assert_eq!(full_stdout.lines().count(), 250);
}

#[tokio::test]
async fn tick_idle_and_alongside_triggers_and_pre_cancelled_preserves_oneshot() {
    let dir = TempDir::new().unwrap();
    let cron_dir = dir.path().join("cron");
    let triggers_dir = cron_dir.join("triggers");
    std::fs::create_dir_all(&triggers_dir).unwrap();
    let now_secs: i64 = 1_780_000_500;
    let now_sys = UNIX_EPOCH + Duration::from_secs(now_secs as u64);
    let old_mtime = now_sys - Duration::from_secs(10);

    let store = Arc::new(Store::with_clock(
        cron_dir.join("jobs.jsonl"),
        Arc::new(move || now_secs),
    ));

    // 1. Pre-cancelled tick & run_one must NOT delete max_runs=1 job or fire notifications.
    let mut oneshot = make_job("preserve-me", "@every 5m", Some(now_secs));
    oneshot.max_runs = 1;
    store.create(oneshot, CreateOptions::default()).unwrap();
    let notif_hits = Arc::new(AtomicUsize::new(0));
    let nh = Arc::clone(&notif_hits);
    let (pre_src, pre_sig) = CancelSource::new();
    pre_src.cancel();

    let err = tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_ok("should-not-run")))),
            cron_dir: Some(cron_dir.clone()),
            notifier: Some(Arc::new(move |_, _| {
                nh.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })),
            ..TickOptions::default()
        },
        Some(pre_sig.clone()),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RoutineError::Cancelled { partial } if partial.fired == 0));
    assert!(
        store.get("preserve-me").is_ok(),
        "pre-cancelled tick must preserve max_runs=1 job"
    );
    assert_eq!(notif_hits.load(Ordering::SeqCst), 0);

    let err2 = run_one(
        Arc::clone(&store),
        "preserve-me",
        TickOptions {
            clock: Some(Arc::new(move || (now_secs, now_sys))),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_ok("should-not-run")))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        Some(pre_sig),
    )
    .await
    .unwrap_err();
    assert!(matches!(err2, RoutineError::Cancelled { .. }));
    assert!(store.get("preserve-me").is_ok());

    // 1b. Cancellation firing inside resolve_now (after store.get, before run_job_locked launch)
    // must return Err(Cancelled), NOT Ok(SkippedLockHeld), and preserve max_runs=1 job.
    let (mid_src, mid_sig) = CancelSource::new();
    let mid_src = Arc::new(mid_src);
    let mid_src_clock = Arc::clone(&mid_src);
    let err3 = run_one(
        Arc::clone(&store),
        "preserve-me",
        TickOptions {
            clock: Some(Arc::new(move || {
                mid_src_clock.cancel();
                (now_secs, now_sys)
            })),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_ok("should-not-run")))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        Some(mid_sig),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err3, RoutineError::Cancelled { .. }),
        "mid-window cancel in run_one must return Err(Cancelled), got {err3:?}"
    );
    assert!(store.get("preserve-me").is_ok());

    // 1c. Cancellation firing inside resolve_now during tick() must return Err(Cancelled) with fired == 0.
    let (mid_tick_src, mid_tick_sig) = CancelSource::new();
    let mid_tick_src = Arc::new(mid_tick_src);
    let mid_tick_clock = Arc::clone(&mid_tick_src);
    let err4 = tick(
        Arc::clone(&store),
        TickOptions {
            clock: Some(Arc::new(move || {
                mid_tick_clock.cancel();
                (now_secs, now_sys)
            })),
            subprocess: Some(Arc::new(|_, _| Ok(cmd_ok("should-not-run")))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        Some(mid_tick_sig),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err4,
        RoutineError::Cancelled { partial } if partial.fired == 0 && partial.considered == 1
    ));
    assert!(store.get("preserve-me").is_ok());

    // 2. Same tick dispatches both due cron job AND trigger file.
    let trig1 = triggers_dir.join("alongside.json");
    std::fs::write(&trig1, r#"{"trigger_id":"with-job","prompt":"hi"}"#).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&trig1)
        .unwrap()
        .set_times(FileTimes::new().set_modified(old_mtime))
        .unwrap();

    let res = tick(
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
    assert_eq!(res.fired, 1);
    assert_eq!(res.triggers_dispatched, 1);
    assert!(!trig1.exists());
    assert!(matches!(
        store.get("preserve-me"),
        Err(RoutineError::JobNotFound(_))
    ));

    // 3. Idle tick (0 due jobs) still dispatches trigger file.
    let trig2 = triggers_dir.join("idle.json");
    std::fs::write(&trig2, r#"{"trigger_id":"idle-trig","prompt":"hi"}"#).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&trig2)
        .unwrap()
        .set_times(FileTimes::new().set_modified(old_mtime))
        .unwrap();

    let res_idle = tick(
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
    assert_eq!(res_idle.fired, 0);
    assert_eq!(res_idle.triggers_dispatched, 1);
    assert!(!trig2.exists());
}
