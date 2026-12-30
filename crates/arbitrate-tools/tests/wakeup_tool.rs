use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use arbitrate_tools::bgjob::SpawnSpec;
use arbitrate_tools::cancel::{CancelSource, ExecContext};
use arbitrate_tools::permission::{Policy, Preference, Workflow};
use arbitrate_tools::registry::{Registry, Tool, ToolError};
use arbitrate_tools::routines::RoutineError;
use arbitrate_tools::routines::flock::FileLock;
use arbitrate_tools::routines::job::{NotifyPolicy, Status};
use arbitrate_tools::routines::store::Store;
use arbitrate_tools::routines::tick::{TickOptions, tick};
use arbitrate_tools::tools::wakeup::WakeupTool;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("arbitrate-wakeup-test-{}-{n}", std::process::id()));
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

fn make_ctx(dir: &Path, workflow: Workflow) -> ExecContext {
    let policy = Arc::new(Policy::new(dir, Preference::Yolo).unwrap());
    policy.set_workflow(workflow);
    ExecContext::new(policy)
}

#[cfg(unix)]
fn ok_spec() -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), "echo woke".into()],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn ok_spec() -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("cmd.exe"),
        args: vec!["/C".into(), "echo woke".into()],
        cwd: None,
        env: None,
    }
}

#[tokio::test]
async fn wakeup_metadata_validation_wire_failures_and_cancel() {
    let dir = TempDir::new().unwrap();
    let cron_dir = dir.path().join("cron");
    let jobs_path = cron_dir.join("jobs.jsonl");
    let now: i64 = 1_780_000_000; // 2026-05-28T20:26:40Z
    let store = Arc::new(Store::with_clock(jobs_path.clone(), Arc::new(move || now)));
    let tool = WakeupTool::new(Arc::clone(&store)).with_clock(Arc::new(move || now));

    assert_eq!(tool.name(), "schedule_wakeup");
    assert!(!tool.is_read_only());
    assert!(tool.description().contains("arbitrate -p"));
    let s1 = tool.schema_json();
    let s2 = tool.schema_json();
    assert_eq!(s1, s2);
    let parsed: serde_json::Value = serde_json::from_str(s1).unwrap();
    assert_eq!(parsed["type"], "object");

    let ctx = make_ctx(dir.path(), Workflow::None);

    // Missing fields, delay_seconds=0, type mismatches, null, and unknown fields -> InvalidArgs.
    for bad in [
        r#"{}"#,
        r#"{"delay_seconds":300}"#,
        r#"{"prompt":"hi"}"#,
        r#"{"delay_seconds":0,"prompt":"hi"}"#,
        r#"{"delay_seconds":null,"prompt":"hi"}"#,
        r#"{"delay_seconds":"60","prompt":"hi"}"#,
        r#"{"delay_seconds":300,"prompt":"hi","extra":1}"#,
    ] {
        let err = tool.execute(&ctx, bad).await.unwrap_err();
        assert!(
            matches!(err, ToolError::InvalidArgs(_)),
            "expected InvalidArgs for {bad}, got {err:?}"
        );
    }

    // Wire-format range / length failures (must not create cron_dir).
    let min_i64_args = format!(r#"{{"delay_seconds":{},"prompt":"hi"}}"#, i64::MIN);
    for (args, expected_reason) in [
        (min_i64_args.as_str(), "delay_too_short"),
        (r#"{"delay_seconds":-10,"prompt":"hi"}"#, "delay_too_short"),
        (r#"{"delay_seconds":1,"prompt":"hi"}"#, "delay_too_short"),
        (r#"{"delay_seconds":59,"prompt":"hi"}"#, "delay_too_short"),
        (r#"{"delay_seconds":86401,"prompt":"hi"}"#, "delay_too_long"),
    ] {
        let out = tool.execute(&ctx, args).await.unwrap();
        assert!(
            out.starts_with(&format!("[schedule: failed reason={expected_reason}]")),
            "unexpected wire output for {args}: {out}"
        );
        if expected_reason == "delay_too_long" {
            assert!(out.contains("24h"));
        }
    }
    assert!(!cron_dir.exists(), "failed validations must not write disk");

    let huge = "a".repeat(32 * 1024 + 1);
    let huge_args = serde_json::json!({"delay_seconds": 300, "prompt": huge}).to_string();
    let out = tool.execute(&ctx, &huge_args).await.unwrap();
    assert!(out.starts_with("[schedule: failed reason=prompt_too_long]"));
    assert!(!cron_dir.exists(), "prompt_too_long must not write disk");

    // Exact inclusive boundaries (60s, 86400s, and 32 KiB prompt) succeed.
    let exact_32k = "b".repeat(32 * 1024);
    for (delay, prompt) in [
        (60i64, "min delay"),
        (86_400i64, "max delay"),
        (300i64, exact_32k.as_str()),
    ] {
        let b_dir = TempDir::new().unwrap();
        let b_store = Arc::new(Store::with_clock(
            b_dir.path().join("jobs.jsonl"),
            Arc::new(move || now),
        ));
        let b_tool = WakeupTool::new(b_store).with_clock(Arc::new(move || now));
        let raw = serde_json::json!({"delay_seconds": delay, "prompt": prompt}).to_string();
        let res = b_tool.execute(&ctx, &raw).await.unwrap();
        assert!(
            res.starts_with("[schedule: waking at "),
            "boundary delay={delay} len={} should succeed, got {res}",
            prompt.len()
        );
    }

    // Cancelled context.
    let (src, sig) = CancelSource::new();
    src.cancel();
    let policy = Arc::new(Policy::new(dir.path(), Preference::Yolo).unwrap());
    let cancelled_ctx = ExecContext::with_cancel(policy, sig);
    let err = tool
        .execute(&cancelled_ctx, r#"{"delay_seconds":300,"prompt":"hi"}"#)
        .await
        .unwrap_err();
    assert!(err.is_cancelled());

    // Store error returns wire failure instead of Err.
    std::fs::create_dir_all(&cron_dir).unwrap();
    std::fs::write(&jobs_path, "not valid json\n").unwrap();
    let out = tool
        .execute(&ctx, r#"{"delay_seconds":300,"prompt":"hi"}"#)
        .await
        .unwrap();
    assert!(out.starts_with("[schedule: failed reason=store_error]"));
}

#[tokio::test]
async fn wakeup_plan_analyze_denied_with_zero_disk_writes_on_empty_and_existing_store() {
    let dir = TempDir::new().unwrap();
    let cron_dir = dir.path().join("cron");
    let jobs_path = cron_dir.join("jobs.jsonl");
    let now: i64 = 1_780_000_000;
    let store = Arc::new(Store::with_clock(jobs_path.clone(), Arc::new(move || now)));
    let tool = Arc::new(WakeupTool::new(Arc::clone(&store)).with_clock(Arc::new(move || now)));

    let mut reg = Registry::new();
    reg.register(tool.clone()).unwrap();

    let plan_ctx = make_ctx(dir.path(), Workflow::PlanAnalyze);
    let args = r#"{"delay_seconds":300,"prompt":"check ci"}"#;

    // 1. Empty directory baseline: both Registry::dispatch and direct execute deny with zero writes.
    let err1 = reg
        .dispatch(&plan_ctx, "schedule_wakeup", args)
        .await
        .unwrap_err();
    assert!(err1.is_denied(), "expected PermissionDenied, got {err1:?}");
    let err2 = tool.execute(&plan_ctx, args).await.unwrap_err();
    assert!(err2.is_denied(), "expected PermissionDenied, got {err2:?}");
    assert!(!cron_dir.exists());

    // 2. Existing jobs.jsonl baseline: contents untouched after PlanAnalyze denial.
    let normal_ctx = make_ctx(dir.path(), Workflow::None);
    let ok = tool.execute(&normal_ctx, args).await.unwrap();
    assert!(ok.starts_with("[schedule: waking at "));
    let before = std::fs::read(&jobs_path).unwrap();

    let err3 = reg
        .dispatch(&plan_ctx, "schedule_wakeup", args)
        .await
        .unwrap_err();
    assert!(err3.is_denied());
    // Validation failures on existing jobs.jsonl must also leave the file byte-identical.
    assert!(
        tool.execute(&normal_ctx, r#"{"delay_seconds":0,"prompt":"x"}"#)
            .await
            .is_err()
    );
    let _ = tool
        .execute(&normal_ctx, r#"{"delay_seconds":10,"prompt":"x"}"#)
        .await
        .unwrap();
    let after = std::fs::read(&jobs_path).unwrap();
    assert_eq!(before, after);
}

#[tokio::test]
async fn wakeup_cancels_while_the_store_write_lock_is_held() {
    let dir = TempDir::new().unwrap();
    let jobs = dir.path().join("jobs.jsonl");
    let lock_path = dir.path().join("jobs.jsonl.lock");
    let store = Arc::new(Store::new(jobs.clone()));
    let tool = WakeupTool::new(store.clone());
    let (source, signal) = CancelSource::new();
    let policy = Arc::new(Policy::new(dir.path(), Preference::Yolo).unwrap());
    let ctx = ExecContext::with_cancel(policy, signal);
    let args = r#"{"delay_seconds":300,"prompt":"check ci"}"#;

    let lock = FileLock::try_lock(&lock_path).unwrap().unwrap();
    let mut execution = tool.execute(&ctx, args);
    std::future::poll_fn(|cx| {
        assert!(execution.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    source.cancel();
    let result = tokio::time::timeout(Duration::from_secs(3), execution).await;
    let jobs_written_while_locked = jobs.exists();
    drop(lock);

    assert!(
        result
            .expect("cancellation must finish while the lock is held")
            .unwrap_err()
            .is_cancelled()
    );
    assert!(!jobs_written_while_locked);
    assert!(store.list().unwrap().is_empty());

    let ctx = make_ctx(dir.path(), Workflow::None);
    let lock = FileLock::try_lock(&lock_path).unwrap().unwrap();
    let mut execution = tool.execute(&ctx, args);
    std::future::poll_fn(|cx| {
        assert!(execution.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    drop(lock);
    let result = tokio::time::timeout(Duration::from_secs(3), execution)
        .await
        .expect("registration must resume after the lock is released")
        .unwrap();
    assert!(result.starts_with("[schedule: waking at "));
    assert_eq!(store.list().unwrap().len(), 1);
}

#[tokio::test]
async fn wakeup_end_to_end_reopen_store_tick_and_auto_delete() {
    let dir = TempDir::new().unwrap();
    let cron_dir = dir.path().join("cron");
    let jobs_path = cron_dir.join("jobs.jsonl");
    let t0: i64 = 1_780_000_000; // 2026-05-28T20:26:40Z

    let store1 = Arc::new(Store::with_clock(jobs_path.clone(), Arc::new(move || t0)));
    let tool = WakeupTool::new(Arc::clone(&store1)).with_clock(Arc::new(move || t0));
    let ctx = make_ctx(dir.path(), Workflow::None);

    let out = tool
        .execute(&ctx, r#"{"delay_seconds":300,"prompt":"check build #42"}"#)
        .await
        .unwrap();
    assert!(
        out.starts_with("[schedule: waking at 2026-05-28T20:31:40Z] (job wakeup-"),
        "unexpected wire output: {out}"
    );

    // Reopen fresh Store (simulating process restart).
    let store2 = Arc::new(Store::new(jobs_path));
    let jobs = store2.list().unwrap();
    assert_eq!(jobs.len(), 1);
    let j = &jobs[0];
    assert!(j.name.starts_with("wakeup-"));
    assert_eq!(j.schedule.raw(), "@every 5m0s");
    assert_eq!(j.next_run_at, Some(t0 + 300));
    assert_eq!(j.max_runs, 1);
    assert!(j.yolo);
    assert_eq!(j.notify, NotifyPolicy::Always);
    assert_eq!(j.last_status, Status::Scheduled);

    // Tick before due -> 0 fired.
    let before_due = t0 + 299;
    let res1 = tick(
        Arc::clone(&store2),
        TickOptions {
            clock: Some(Arc::new(move || {
                (
                    before_due,
                    UNIX_EPOCH + Duration::from_secs(before_due as u64),
                )
            })),
            subprocess: Some(Arc::new(|_, _| Ok(ok_spec()))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(res1.fired, 0);
    assert_eq!(store2.list().unwrap().len(), 1);

    // Tick at due -> 1 fired, executed, and auto-deleted.
    let at_due = t0 + 300;
    let res2 = tick(
        Arc::clone(&store2),
        TickOptions {
            clock: Some(Arc::new(move || {
                (at_due, UNIX_EPOCH + Duration::from_secs(at_due as u64))
            })),
            subprocess: Some(Arc::new(|_, _| Ok(ok_spec()))),
            cron_dir: Some(cron_dir.clone()),
            ..TickOptions::default()
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(res2.fired, 1);
    assert!(matches!(
        store2.get(&j.name),
        Err(RoutineError::JobNotFound(_))
    ));
    assert!(store2.list().unwrap().is_empty());
}
