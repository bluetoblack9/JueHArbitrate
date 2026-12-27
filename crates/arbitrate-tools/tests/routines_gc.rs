use std::fs::FileTimes;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arbitrate_tools::routines::gc::{
    DEFAULT_MALFORMED_KEEP_RECENT, DEFAULT_MALFORMED_MAX_AGE_SECS, DEFAULT_RUNS_KEEP_RECENT,
    DEFAULT_RUNS_MAX_AGE_SECS, GcOptions, RetentionAxis, gc_malformed_triggers, gc_runs,
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("arbitrate-gc-test-{}-{n}", std::process::id()));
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

fn touch_with_mtime(path: &Path, mtime: SystemTime) {
    let f = std::fs::File::create(path).unwrap();
    f.set_times(FileTimes::new().set_modified(mtime)).unwrap();
}

#[test]
fn gc_defaults_missing_dir_empty_dir_and_both_disabled() {
    assert_eq!(DEFAULT_RUNS_KEEP_RECENT, 100);
    assert_eq!(DEFAULT_RUNS_MAX_AGE_SECS, 30 * 86_400);
    assert_eq!(DEFAULT_MALFORMED_KEEP_RECENT, 20);
    assert_eq!(DEFAULT_MALFORMED_MAX_AGE_SECS, 14 * 86_400);

    assert!(gc_runs(Path::new(""), GcOptions::default()).is_err());
    assert!(gc_malformed_triggers(Path::new(""), GcOptions::default()).is_err());

    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("nope");
    assert_eq!(gc_runs(&missing, GcOptions::default()).unwrap().removed, 0);

    // Both axes disabled -> zero deletions.
    let now = UNIX_EPOCH + Duration::from_secs(1_780_000_000);
    touch_with_mtime(
        &dir.path().join("old.jsonl"),
        now - Duration::from_secs(999 * 86_400),
    );
    let rep = gc_runs(
        dir.path(),
        GcOptions {
            keep_recent: RetentionAxis::Disabled,
            max_age_secs: RetentionAxis::Disabled,
            now: Some(now),
        },
    )
    .unwrap();
    assert_eq!(rep.removed, 0);
    assert!(dir.path().join("old.jsonl").exists());
}

#[test]
fn gc_runs_count_age_tiebreak_protects_lock_dirs_and_symlinks() {
    let dir = TempDir::new().unwrap();
    let now = UNIX_EPOCH + Duration::from_secs(1_780_000_000);

    // Same-second tiebreak: higher filename kept.
    touch_with_mtime(&dir.path().join("20260528-100000-a.jsonl"), now);
    touch_with_mtime(&dir.path().join("20260528-100000-b.jsonl"), now);
    touch_with_mtime(&dir.path().join("20260528-100000-c.jsonl"), now);
    // Older than max_age (100s) even if within count.
    touch_with_mtime(
        &dir.path().join("20260520-000000-old.jsonl"),
        now - Duration::from_secs(500),
    );
    // Per-job lock file MUST NEVER be deleted.
    touch_with_mtime(
        &dir.path().join("nightly.lock"),
        now - Duration::from_secs(10_000),
    );
    // Subdir ending in .jsonl must be skipped.
    std::fs::create_dir(dir.path().join("nested.jsonl")).unwrap();

    #[cfg(unix)]
    {
        let target = dir.path().join("outside.txt");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("link.jsonl")).unwrap();
    }

    let rep = gc_runs(
        dir.path(),
        GcOptions {
            keep_recent: RetentionAxis::Limit(2),
            max_age_secs: RetentionAxis::Limit(100),
            now: Some(now),
        },
    )
    .unwrap();

    assert_eq!(rep.removed, 2);
    assert!(rep.errors.is_empty());
    assert!(dir.path().join("20260528-100000-c.jsonl").exists());
    assert!(dir.path().join("20260528-100000-b.jsonl").exists());
    assert!(!dir.path().join("20260528-100000-a.jsonl").exists());
    assert!(!dir.path().join("20260520-000000-old.jsonl").exists());
    assert!(dir.path().join("nightly.lock").exists());
    assert!(dir.path().join("nested.jsonl").is_dir());
    #[cfg(unix)]
    assert!(dir.path().join("link.jsonl").symlink_metadata().is_ok());
}

#[test]
fn gc_malformed_triggers_only_removes_json_suffix() {
    let dir = TempDir::new().unwrap();
    let now = UNIX_EPOCH + Duration::from_secs(1_780_000_000);
    let old = now - Duration::from_secs(20 * 86_400);

    touch_with_mtime(&dir.path().join("bad1.json"), old);
    touch_with_mtime(&dir.path().join("bad2.json"), now);
    touch_with_mtime(&dir.path().join("note.txt"), old);
    touch_with_mtime(&dir.path().join("keep.jsonl"), old);

    let rep = gc_malformed_triggers(
        dir.path(),
        GcOptions {
            keep_recent: RetentionAxis::Default,
            max_age_secs: RetentionAxis::Default,
            now: Some(now),
        },
    )
    .unwrap();

    assert_eq!(rep.removed, 1);
    assert!(!dir.path().join("bad1.json").exists());
    assert!(dir.path().join("bad2.json").exists());
    assert!(dir.path().join("note.txt").exists());
    assert!(dir.path().join("keep.jsonl").exists());
}
