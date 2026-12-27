use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::thread;

use arbitrate_tools::routines::RoutineError;
use arbitrate_tools::routines::job::{Job, NotifyPolicy, Status};
use arbitrate_tools::routines::schedule::Schedule;
use arbitrate_tools::routines::store::{CreateOptions, MarkRunOutcome, Store};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("arbitrate-store-test-{}-{n}", std::process::id()));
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

fn sample_job(name: &str, sched: &str, prompt: &str) -> Job {
    Job {
        name: name.into(),
        schedule: Schedule::parse(sched).unwrap(),
        prompt: prompt.into(),
        project_root: String::new(),
        created_at: 0,
        next_run_at: None,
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

#[test]
fn list_on_missing_file_returns_empty_and_creates_nothing() {
    let dir = TempDir::new().unwrap();
    let cron_dir = dir.path().join("cron");
    let store = Store::new(cron_dir.join("jobs.jsonl"));

    assert!(store.list().unwrap().is_empty());
    assert!(
        !cron_dir.exists(),
        "read-only list must not create cron dir"
    );

    // Existing jobs.jsonl without a .lock file must still read cleanly without creating .lock.
    std::fs::create_dir_all(&cron_dir).unwrap();
    let jobs_path = cron_dir.join("jobs.jsonl");
    let line = sample_job("readonly-job", "@hourly", "check")
        .to_v1_json_line()
        .unwrap();
    std::fs::write(&jobs_path, format!("{line}\n")).unwrap();
    let listed = store.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "readonly-job");
    assert!(
        !cron_dir.join("jobs.jsonl.lock").exists(),
        "read-only list must not create jobs.jsonl.lock"
    );
}

#[test]
fn create_list_sorted_get_delete_and_duplicate_guard() {
    let dir = TempDir::new().unwrap();
    let now = Arc::new(AtomicI64::new(1_780_000_000));
    let clock = Arc::clone(&now);
    let store = Store::with_clock(
        dir.path().join("jobs.jsonl"),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );

    let created_b = store
        .create(
            sample_job("beta", "@every 5m", "do b"),
            CreateOptions::default(),
        )
        .unwrap();
    assert_eq!(created_b.created_at, 1_780_000_000);
    assert_eq!(created_b.next_run_at, Some(1_780_000_300));
    assert_eq!(created_b.last_status, Status::Scheduled);
    assert_eq!(created_b.notify, NotifyPolicy::Always);

    store
        .create(
            sample_job("alpha", "@hourly", "do a"),
            CreateOptions::default(),
        )
        .unwrap();

    // Sorted by name.
    let names: Vec<_> = store.list().unwrap().into_iter().map(|j| j.name).collect();
    assert_eq!(names, vec!["alpha", "beta"]);

    // Duplicate without force returns JobExists and preserves original.
    let dup = store.create(
        sample_job("alpha", "@daily", "overwrite"),
        CreateOptions::default(),
    );
    assert!(matches!(dup, Err(RoutineError::JobExists(_))));
    assert_eq!(store.get("alpha").unwrap().prompt, "do a");

    // Delete & missing.
    store.delete("alpha").unwrap();
    assert!(matches!(
        store.get("alpha"),
        Err(RoutineError::JobNotFound(_))
    ));
    assert!(matches!(
        store.delete("alpha"),
        Err(RoutineError::JobNotFound(_))
    ));

    // No orphan temp files remain.
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp"), "unexpected leftover tmp: {name}");
    }
}

#[test]
fn create_force_recomputes_next_run_and_preserves_history() {
    let dir = TempDir::new().unwrap();
    let now = Arc::new(AtomicI64::new(1_780_000_000));
    let clock = Arc::clone(&now);
    let store = Store::with_clock(
        dir.path().join("jobs.jsonl"),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );

    store
        .create(
            sample_job("x", "@every 5m", "first"),
            CreateOptions::default(),
        )
        .unwrap();
    store
        .mark_run("x", "run-1", Status::Completed, "", 1_780_000_300)
        .unwrap();
    let before = store.get("x").unwrap();

    now.store(1_780_000_500, Ordering::SeqCst);
    let mut updated = sample_job("x", "@hourly", "second");
    updated.notify = NotifyPolicy::OnFailure;
    store
        .create(updated, CreateOptions { force: true })
        .unwrap();

    let after = store.get("x").unwrap();
    assert_eq!(after.prompt, "second");
    assert_eq!(after.schedule.raw(), "@hourly");
    assert_eq!(after.notify, NotifyPolicy::OnFailure);
    // New schedule's next_run_at takes effect (now + 3600), not old 5m next_run_at.
    assert_eq!(after.next_run_at, Some(1_780_000_500 + 3_600));
    // Historical accounting preserved.
    assert_eq!(after.created_at, before.created_at);
    assert_eq!(after.run_count, before.run_count);
    assert_eq!(after.last_run_at, before.last_run_at);
    assert_eq!(after.last_run_id, before.last_run_id);
    assert_eq!(after.last_status, Status::Completed);
}

#[test]
fn mark_run_advances_and_auto_deletes_at_max_runs() {
    let dir = TempDir::new().unwrap();
    let store = Store::with_clock(dir.path().join("jobs.jsonl"), Arc::new(|| 1_780_000_000));

    let mut oneshot = sample_job("wakeup", "@every 5m", "ping");
    oneshot.max_runs = 1;
    oneshot.next_run_at = Some(1_780_000_120);
    store.create(oneshot, CreateOptions::default()).unwrap();
    assert_eq!(
        store.get("wakeup").unwrap().next_run_at,
        Some(1_780_000_120)
    );

    let out = store
        .mark_run("wakeup", "r1", Status::Completed, "", 1_780_000_125)
        .unwrap();
    assert_eq!(out, MarkRunOutcome::Deleted);
    assert!(matches!(
        store.get("wakeup"),
        Err(RoutineError::JobNotFound(_))
    ));

    let mut three = sample_job("multi", "@every 5m", "p");
    three.max_runs = 3;
    store.create(three, CreateOptions::default()).unwrap();
    for i in 1..=2 {
        let res = store
            .mark_run(
                "multi",
                &format!("r{i}"),
                Status::Completed,
                "",
                1_780_000_000 + i * 300,
            )
            .unwrap();
        assert!(matches!(res, MarkRunOutcome::Updated(j) if j.run_count == i as u32));
    }
    let last = store
        .mark_run("multi", "r3", Status::Failed, "boom", 1_780_001_000)
        .unwrap();
    assert_eq!(last, MarkRunOutcome::Deleted);
    assert!(matches!(
        store.mark_run("missing", "r", Status::Completed, "", 1_780_001_000),
        Err(RoutineError::JobNotFound(_))
    ));
}

#[test]
fn corrupt_unknown_version_and_duplicate_lines_fail_hard() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("jobs.jsonl");
    let store = Store::new(path.clone());

    let valid = sample_job("a", "@every 5m", "p").to_v1_json_line().unwrap();

    // Corrupt line fails hard instead of silently skipping.
    std::fs::write(&path, format!("{valid}\nnot json at all\n")).unwrap();
    assert!(matches!(
        store.list(),
        Err(RoutineError::CorruptStore { line: 2, .. })
    ));

    // Unknown schema version fails hard.
    std::fs::write(
        &path,
        r#"{"schema_version":99,"name":"a","schedule":"@hourly","prompt":"p","created_at":1}"#,
    )
    .unwrap();
    assert!(matches!(
        store.list(),
        Err(RoutineError::CorruptStore { line: 1, .. })
    ));

    // Duplicate name fails hard.
    std::fs::write(&path, format!("{valid}\n{valid}\n")).unwrap();
    assert!(matches!(
        store.list(),
        Err(RoutineError::CorruptStore { line: 2, .. })
    ));
}

#[test]
fn concurrent_creates_and_reads_are_race_free() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(Store::with_clock(
        dir.path().join("jobs.jsonl"),
        Arc::new(|| 1_780_000_000),
    ));

    let mut handles = Vec::new();
    for i in 0..8 {
        let s = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            s.create(
                sample_job(&format!("job-{i}"), "@every 5m", "work"),
                CreateOptions::default(),
            )
            .unwrap();
        }));
    }
    for _ in 0..4 {
        let s = Arc::clone(&store);
        handles.push(thread::spawn(move || {
            for _ in 0..20 {
                let _ = s.list().unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(store.list().unwrap().len(), 8);
}
