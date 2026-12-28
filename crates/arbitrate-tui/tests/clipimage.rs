use arbitrate_tools::cancel::CancelSource;
use arbitrate_tui::clipimage::{GrabError, GrabOptions, grab, read_clipboard_text_with};
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

#[path = "fixtures/test_dir.rs"]
mod test_dir;
use test_dir::TestDir;

fn command(root: &Path, mode: &str) -> Vec<OsString> {
    let child = root.join(format!("clipboard-child{}", std::env::consts::EXE_SUFFIX));
    if !child.is_file() {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/clipboard_child.rs");
        let output = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .args(["--edition", "2024"])
            .arg(source)
            .arg("-o")
            .arg(&child)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // macOS can spend minutes launching a freshly linked binary. Finish fixture
        // setup before the timed clipboard operation, including cancellation probes.
        #[cfg(target_os = "macos")]
        assert!(
            Command::new(&child)
                .arg("empty-text")
                .status()
                .unwrap()
                .success()
        );
    }
    vec![child.into(), mode.into()]
}

fn options(root: &Path, mode: &str) -> GrabOptions {
    GrabOptions {
        cache_dir: root.join("cache 空 格 '"),
        command: command(root, mode),
        ..GrabOptions::default()
    }
}

#[tokio::test]
async fn concurrent_commands_get_distinct_paths() {
    let root = TestDir::new();
    let (_source, signal) = CancelSource::new();
    let (a, b) = tokio::join!(
        grab(&signal, options(&root.0, "image")),
        grab(&signal, options(&root.0, "image"))
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert_ne!(a, b);
    assert_eq!(std::fs::read(a).unwrap(), b"fake png");
    assert_eq!(std::fs::read(b).unwrap(), b"fake png");
}

#[tokio::test]
async fn unsuccessful_commands_leave_no_files() {
    let root = TestDir::new();
    let (_source, signal) = CancelSource::new();
    let dir = options(&root.0, "empty").cache_dir.join("clipboard");
    for mode in ["empty", "fail", "slow"] {
        assert!(matches!(
            grab(&signal, options(&root.0, mode)).await,
            Err(GrabError::ErrNoImage)
        ));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn parent_cancellation_reaps_child_and_removes_partial_output() {
    let root = TestDir::new();
    let (source, signal) = CancelSource::new();
    let mut options = options(&root.0, "locked-slow");
    let lock_path = root.0.join("child.lock");
    options.command.push(lock_path.as_os_str().to_owned());
    let dir = options.cache_dir.join("clipboard");
    let cancel_after_write = async {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if std::fs::read_dir(&dir).is_ok_and(|mut entries| {
                    entries.any(|entry| {
                        entry.is_ok_and(|entry| {
                            std::fs::metadata(entry.path()).is_ok_and(|m| m.len() > 0)
                        })
                    })
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        source.cancel();
    };
    let (result, ()) = tokio::join!(grab(&signal, options), cancel_after_write);
    assert!(matches!(result, Err(GrabError::Cancelled)));
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path)
        .unwrap();
    lock.try_lock().expect("child exited before grab returned");
}

#[tokio::test]
async fn text_preserves_utf8_and_trailing_whitespace() {
    let root = TestDir::new();
    let (_source, signal) = CancelSource::new();
    assert_eq!(
        read_clipboard_text_with(&signal, command(&root.0, "text"))
            .await
            .unwrap(),
        "中文\n第二行 \n"
    );
    assert_eq!(
        read_clipboard_text_with(&signal, command(&root.0, "empty-text"))
            .await
            .unwrap(),
        ""
    );
    assert!(
        read_clipboard_text_with(&signal, command(&root.0, "fail-text"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn pre_cancelled_grab_leaves_cache_and_temp_untouched() {
    let root = TestDir::new();
    let (source, signal) = CancelSource::new();
    let options = options(&root.0, "image");
    let cache = options.cache_dir.clone();
    source.cancel();
    assert!(matches!(
        grab(&signal, options).await,
        Err(GrabError::Cancelled)
    ));
    assert!(!cache.exists());
}

#[tokio::test]
async fn no_save_rejects_overlap_with_missing_protected_directory() {
    let root = TestDir::new();
    let (_source, signal) = CancelSource::new();
    let mut options = options(&root.0, "image");
    let temp = root.0.join("missing");
    options.no_save = true;
    options.temp_root = Some(temp.clone());
    options.protected_dirs = vec![temp.join("arbitrate-clipboard").join(".arbitrate")];
    let cache = options.cache_dir.clone();
    assert!(matches!(
        grab(&signal, options).await,
        Err(GrabError::ErrNoImage)
    ));
    assert!(!cache.exists());
    assert!(!temp.exists());
}

#[tokio::test]
async fn unavailable_cache_falls_back_to_app_directory() {
    let root = TestDir::new();
    let (_source, signal) = CancelSource::new();
    let mut options = options(&root.0, "image");
    std::fs::write(&options.cache_dir, b"occupied").unwrap();
    let temp = root.0.join("temp");
    options.temp_root = Some(temp.clone());
    assert_eq!(
        grab(&signal, options).await.unwrap().parent().unwrap(),
        arbitrate_core::paths::canonical_project_root(&temp)
            .unwrap()
            .join("arbitrate-clipboard")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn linked_cache_leaf_never_collects_or_writes_to_its_target() {
    use std::fs;
    let root = TestDir::new();
    let (_source, signal) = CancelSource::new();
    let mut options = options(&root.0, "image");
    let outside = root.0.join("unrelated");
    fs::create_dir(&outside).unwrap();
    let keep = outside.join("clip-old.png");
    fs::write(&keep, b"unrelated image").unwrap();
    fs::File::open(&keep)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1))
        .unwrap();
    fs::create_dir(&options.cache_dir).unwrap();
    std::os::unix::fs::symlink(&outside, options.cache_dir.join("clipboard")).unwrap();
    let temp = root.0.join("temp");
    options.temp_root = Some(temp.clone());
    let result = grab(&signal, options).await;
    assert_eq!(fs::read(keep).unwrap(), b"unrelated image");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    assert_eq!(
        result.unwrap().parent().unwrap(),
        temp.canonicalize().unwrap().join("arbitrate-clipboard")
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn no_save_rejects_case_alias_before_creating_the_leaf() {
    let root = TestDir::new();
    let (_source, signal) = CancelSource::new();
    let mut options = options(&root.0, "image");
    let temp = root.0.join("absent");
    options.no_save = true;
    options.temp_root = Some(temp.clone());
    options.protected_dirs = vec![temp.join("ARBITRATE-CLIPBOARD")];
    assert!(matches!(
        grab(&signal, options).await,
        Err(GrabError::ErrNoImage)
    ));
    assert!(!temp.exists());
}

#[test]
fn cancelling_queued_preparation_does_not_wait_for_the_blocking_pool() {
    let root = TestDir::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let (started, ready) = tokio::sync::oneshot::channel();
        let occupied = tokio::task::spawn_blocking(move || {
            let _ = started.send(());
            let _ = held.recv_timeout(Duration::from_secs(5));
        });
        ready.await.unwrap();
        let (source, signal) = CancelSource::new();
        let cache = root.0.join("cache");
        let queued = grab(
            &signal,
            GrabOptions {
                command: vec!["absent-test-command".into()],
                cache_dir: cache.clone(),
                ..GrabOptions::default()
            },
        );
        tokio::pin!(queued);
        tokio::select! {
            biased;
            result = &mut queued => panic!("unexpected early result: {result:?}"),
            _ = std::future::ready(()) => {}
        }
        source.cancel();
        let result = tokio::time::timeout(Duration::from_secs(1), queued).await;
        drop(release);
        occupied.await.unwrap();
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        assert!(
            matches!(result, Ok(Err(GrabError::Cancelled))),
            "{result:?}"
        );
        assert!(!cache.exists());
    });
}
