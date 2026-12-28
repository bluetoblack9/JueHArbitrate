use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use arbitrate_tools::routines::flock::FileLock;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("arbitrate-flock-test-{}-{n}", std::process::id()));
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

const HOLDER_ENV: &str = "ARBITRATE_FLOCK_TEST_HOLD_PATH";

#[test]
fn try_lock_acquire_release_and_lazy_mkdir() {
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join("nested").join("cron").join("tick.lock");
    assert!(!lock_path.parent().unwrap().exists());

    let lock = FileLock::try_lock(&lock_path)
        .unwrap()
        .expect("fresh lock must succeed");
    assert!(lock_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let parent_mode = std::fs::metadata(lock_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(parent_mode, 0o700, "lazy-created parent dir must be 0700");
        let file_mode = std::fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "lock file must be 0600");
    }
    lock.unlock().unwrap();
    // Lock file stays on disk (D08 permanent inode contract) and can be re-acquired.
    assert!(lock_path.exists());

    let lock2 = FileLock::try_lock(&lock_path)
        .unwrap()
        .expect("re-acquire after unlock must succeed");
    drop(lock2);

    let lock3 = FileLock::try_lock(&lock_path)
        .unwrap()
        .expect("re-acquire after drop must succeed");
    lock3.unlock().unwrap();
}

#[test]
fn try_lock_rejects_directory_and_symlink() {
    let dir = TempDir::new().unwrap();
    let sub = dir.path().join("as-dir");
    std::fs::create_dir(&sub).unwrap();
    assert!(
        FileLock::try_lock(&sub).is_err(),
        "locking a directory must fail"
    );

    #[cfg(unix)]
    {
        let target = dir.path().join("real.lock");
        std::fs::write(&target, b"").unwrap();
        let link = dir.path().join("sym.lock");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(
            FileLock::try_lock(&link).is_err(),
            "locking a symlink must fail"
        );
    }
}

/// Cross-process helper invoked via `std::env::current_exe()` so Unix & Windows both test
/// real OS cross-process `File::try_lock` contention without shell scripts.
#[test]
fn cross_process_lock_holder_helper() {
    let Ok(path) = std::env::var(HOLDER_ENV) else {
        return;
    };
    let lock = FileLock::try_lock(std::path::Path::new(&path))
        .expect("helper try_lock io")
        .expect("helper must acquire lock");
    let mut out = std::io::stdout().lock();
    writeln!(out, "LOCKED").unwrap();
    out.flush().unwrap();
    // Wait until parent closes stdin.
    let mut buf = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut buf);
    lock.unlock().unwrap();
}

#[test]
fn try_lock_held_by_another_process_returns_none() {
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join("tick.lock");

    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args(["--exact", "cross_process_lock_holder_helper", "--nocapture"])
        .env(HOLDER_ENV, &lock_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "helper exited before printing LOCKED");
        if line.trim() == "LOCKED" {
            break;
        }
    }

    // While child holds the lock, parent try_lock MUST return Ok(None) (not Err).
    let attempt = FileLock::try_lock(&lock_path).expect("contended try_lock must not error");
    assert!(
        attempt.is_none(),
        "lock held by another process must return Ok(None)"
    );

    // Close child's stdin to let it release and exit.
    drop(child.stdin.take());
    let status = child.wait().unwrap();
    assert!(status.success(), "helper exited with {status}");

    // Now parent acquires cleanly.
    let acquired = FileLock::try_lock(&lock_path)
        .unwrap()
        .expect("lock must be acquirable after holder exits");
    acquired.unlock().unwrap();
}
