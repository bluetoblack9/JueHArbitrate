use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use arbitrate_tools::routines::run::{RunRecorder, new_run_id};
use serde_json::Value;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("arbitrate-run-test-{}-{n}", std::process::id()));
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

#[test]
fn new_run_id_format_and_same_second_uniqueness() {
    let ts = 1_780_000_000; // 2026-05-28T20:26:40Z
    let mut seen = HashSet::with_capacity(500);
    for _ in 0..500 {
        let id = new_run_id(ts);
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts.len(), 3, "unexpected run_id shape: {id}");
        assert_eq!(parts[0].len(), 8);
        assert_eq!(parts[1].len(), 6);
        assert_eq!(parts[2].len(), 16);
        assert!(
            parts[2]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "suffix must be lowercase hex: {id}"
        );
        assert!(seen.insert(id), "duplicate run_id generated in same second");
    }
}

#[test]
fn recorder_writes_v1_header_and_terminal_event_shapes() {
    let dir = TempDir::new().unwrap();
    let runs_dir = dir.path().join("runs");
    let clock = Arc::new(|| 1_780_000_010);

    let rec = RunRecorder::with_clock(
        &runs_dir,
        "20260528-202640-0123456789abcdef",
        "nightly",
        "/tmp/proj",
        vec!["arbitrate".into(), "-p".into(), "hi".into()],
        true,
        1_780_000_000,
        clock.clone(),
    )
    .unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(rec.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    rec.write_stdout("hello\n").unwrap();
    rec.write_stderr("warn\n").unwrap();
    rec.write_completed(0, 1234, "hello").unwrap();
    rec.close().unwrap();
    // Idempotent close.
    rec.close().unwrap();
    // Writes after close fail cleanly without panic.
    assert!(rec.write_stdout("late").is_err());

    let content = std::fs::read_to_string(rec.path()).unwrap();
    let lines: Vec<Value> = content
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0]["schema_version"], 1);
    assert_eq!(lines[0]["run_id"], "20260528-202640-0123456789abcdef");
    assert_eq!(lines[0]["job_name"], "nightly");
    assert_eq!(lines[0]["started_at"], 1_780_000_000);
    assert_eq!(lines[0]["project_root"], "/tmp/proj");
    assert_eq!(lines[0]["yolo"], true);

    assert_eq!(lines[1]["event"], "stdout");
    assert_eq!(lines[1]["ts"], 1_780_000_010);
    assert_eq!(lines[1]["data"], "hello\n");

    assert_eq!(lines[2]["event"], "stderr");
    assert_eq!(lines[2]["data"], "warn\n");

    assert_eq!(lines[3]["event"], "completed");
    assert_eq!(lines[3]["exit_code"], 0);
    assert_eq!(lines[3]["duration_ms"], 1234);
    assert_eq!(lines[3]["summary"], "hello");

    // Failed & killed shapes.
    let rec2 = RunRecorder::with_clock(
        &runs_dir,
        "20260528-202641-0123456789abcdef",
        "nightly",
        "",
        vec!["arbitrate".into()],
        false,
        1_780_000_001,
        clock.clone(),
    )
    .unwrap();
    rec2.write_failed(2, 500, "exit status 2").unwrap();
    rec2.write_killed("timeout", 900).unwrap();
    rec2.close().unwrap();

    let lines2: Vec<Value> = std::fs::read_to_string(rec2.path())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines2[1]["event"], "failed");
    assert_eq!(lines2[1]["exit_code"], 2);
    assert_eq!(lines2[1]["error"], "exit status 2");
    assert_eq!(lines2[2]["event"], "killed");
    assert_eq!(lines2[2]["reason"], "timeout");
    assert_eq!(lines2[2]["duration_ms"], 900);
}

#[test]
fn recorder_exclusive_open_and_concurrent_streams_serialized() {
    let dir = TempDir::new().unwrap();
    let runs_dir = dir.path().join("runs");
    let rec = Arc::new(
        RunRecorder::create(
            &runs_dir,
            "run-dup",
            "job",
            "",
            vec!["bin".into()],
            false,
            1_780_000_000,
        )
        .unwrap(),
    );

    // Empty runs_dir and file-as-runs_dir fail instead of writing into CWD.
    assert!(
        RunRecorder::create(
            Path::new(""),
            "ok-empty-dir",
            "job",
            "",
            vec!["bin".into()],
            false,
            1
        )
        .is_err()
    );
    let file_as_dir = dir.path().join("not-a-dir");
    std::fs::write(&file_as_dir, b"x").unwrap();
    assert!(
        RunRecorder::create(
            &file_as_dir,
            "ok-file-dir",
            "job",
            "",
            vec!["bin".into()],
            false,
            1
        )
        .is_err()
    );

    // Invalid run_id (empty, traversal, drive prefix, NUL) and empty job_name fail.
    for bad_id in ["", "../escape", "a/b", "D:escape", "bad\0id"] {
        assert!(
            RunRecorder::create(&runs_dir, bad_id, "job", "", vec!["bin".into()], false, 1)
                .is_err(),
            "expected error for bad run_id {bad_id:?}"
        );
    }
    assert!(RunRecorder::create(&runs_dir, "ok-id", "", "", vec!["bin".into()], false, 1).is_err());

    // Duplicate run_id fails via create_new.
    assert!(
        RunRecorder::create(
            &runs_dir,
            "run-dup",
            "job",
            "",
            vec!["bin".into()],
            false,
            1
        )
        .is_err()
    );

    let r1 = Arc::clone(&rec);
    let r2 = Arc::clone(&rec);
    let h1 = thread::spawn(move || {
        for i in 0..50 {
            r1.write_stdout(&format!("out-{i}")).unwrap();
        }
    });
    let h2 = thread::spawn(move || {
        for i in 0..50 {
            r2.write_stderr(&format!("err-{i}")).unwrap();
        }
    });
    h1.join().unwrap();
    h2.join().unwrap();
    rec.close().unwrap();

    let content = std::fs::read_to_string(rec.path()).unwrap();
    let lines: Vec<Value> = content
        .lines()
        .map(|l| serde_json::from_str(l).expect("each concurrent line must be valid JSON"))
        .collect();
    assert_eq!(lines.len(), 101); // 1 header + 100 events
}
