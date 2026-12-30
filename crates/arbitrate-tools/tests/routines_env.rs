use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use arbitrate_tools::routines::RoutineError;
use arbitrate_tools::routines::env::{load_env_file, merge_env, merge_env_with_case_folding};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("arbitrate-env-test-{}-{n}", std::process::id()));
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
fn load_env_file_missing_returns_none_and_parses_dotenv_rules() {
    let dir = TempDir::new().unwrap();
    assert_eq!(load_env_file(&dir.path().join("missing")).unwrap(), None);

    let env_path = dir.path().join("env");
    std::fs::write(
        &env_path,
        "\
# leading comment
   # indented comment

PLAIN=hello
EMPTY=
WITH_EQ=a=b=c
DOUBLE=\"quoted value\\n\"
SINGLE='single value'
UNBALANCED_D=\"stray
UNBALANCED_S='stray
DUP=first
DUP=second
SPACED_KEY  =value
",
    )
    .unwrap();

    let map = load_env_file(&env_path).unwrap().expect("some map");
    assert_eq!(map.get("PLAIN").map(String::as_str), Some("hello"));
    assert_eq!(map.get("EMPTY").map(String::as_str), Some(""));
    assert_eq!(map.get("WITH_EQ").map(String::as_str), Some("a=b=c"));
    assert_eq!(
        map.get("DOUBLE").map(String::as_str),
        Some("quoted value\\n")
    );
    assert_eq!(map.get("SINGLE").map(String::as_str), Some("single value"));
    assert_eq!(map.get("UNBALANCED_D").map(String::as_str), Some("\"stray"));
    assert_eq!(map.get("UNBALANCED_S").map(String::as_str), Some("'stray"));
    assert_eq!(map.get("DUP").map(String::as_str), Some("second"));
    assert_eq!(map.get("SPACED_KEY").map(String::as_str), Some("value"));
}

#[test]
fn load_env_file_rejects_malformed_lines_and_directory() {
    let dir = TempDir::new().unwrap();
    assert!(matches!(
        load_env_file(dir.path()),
        Err(RoutineError::Env(_))
    ));

    let no_eq = dir.path().join("no_eq");
    std::fs::write(&no_eq, "KEY_ONLY\n").unwrap();
    let err = load_env_file(&no_eq).unwrap_err();
    assert!(matches!(err, RoutineError::Env(_)));
    assert!(
        err.to_string().contains(":1"),
        "expected line number: {err}"
    );
    assert!(!err.to_string().contains("KEY_ONLY"));

    let empty_key = dir.path().join("empty_key");
    std::fs::write(&empty_key, "OK=1\n=val\n").unwrap();
    let err = load_env_file(&empty_key).unwrap_err();
    assert!(matches!(err, RoutineError::Env(_)));
    assert!(
        err.to_string().contains(":2"),
        "expected line number: {err}"
    );
    assert!(!err.to_string().contains("=val"));
}

#[cfg(unix)]
#[test]
fn env_overlay_rejects_fifo_without_waiting_for_a_writer() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("env");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(load_env_file(&path)).unwrap());
    assert!(matches!(
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("env reader blocked"),
        Err(RoutineError::Env(_))
    ));
}

#[test]
fn merge_env_deduplicates_deterministically_for_unix_and_windows() {
    let base = vec![
        ("PATH".into(), "/usr/bin".into()),
        ("Path".into(), "C:\\Windows".into()),
        ("DEEPSEEK_API_KEY".into(), "old".into()),
        ("KEEP".into(), "yes".into()),
    ];
    let base_snapshot = base.clone();

    assert_eq!(merge_env(&base, None), base);
    assert_eq!(merge_env(&base, Some(&BTreeMap::new())), base);
    assert_eq!(base, base_snapshot, "base must not be mutated");

    let mut overlay = BTreeMap::new();
    overlay.insert("DEEPSEEK_API_KEY".into(), "new".into());
    overlay.insert("PATH".into(), "/custom/bin".into());
    overlay.insert("ALPHA".into(), "1".into());

    // Exact match (Unix semantics): removes exact "PATH" and "DEEPSEEK_API_KEY", keeps "Path".
    let unix_merged = merge_env_with_case_folding(&base, Some(&overlay), false);
    assert_eq!(
        unix_merged,
        vec![
            ("Path".into(), "C:\\Windows".into()),
            ("KEEP".into(), "yes".into()),
            ("ALPHA".into(), "1".into()),
            ("DEEPSEEK_API_KEY".into(), "new".into()),
            ("PATH".into(), "/custom/bin".into()),
        ]
    );

    // ASCII case-insensitive match (Windows semantics): removes both "PATH" and "Path".
    let win_merged = merge_env_with_case_folding(&base, Some(&overlay), true);
    assert_eq!(
        win_merged,
        vec![
            ("KEEP".into(), "yes".into()),
            ("ALPHA".into(), "1".into()),
            ("DEEPSEEK_API_KEY".into(), "new".into()),
            ("PATH".into(), "/custom/bin".into()),
        ]
    );
}
