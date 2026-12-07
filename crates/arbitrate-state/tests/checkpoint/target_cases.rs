use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use arbitrate_core::paths::canonical_project_root;
use arbitrate_state::checkpoint::{
    CheckpointConfig, CheckpointError, CheckpointEvent, CheckpointManager, CheckpointSink,
    FileEventKind, RedoOptions, UndoOptions,
};

struct Area {
    root: PathBuf,
    project: PathBuf,
}

impl Area {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "arbitrate-target-case-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("project")).unwrap();
        let root = canonical_project_root(&root).unwrap();
        Self {
            project: root.join("project"),
            root,
        }
    }

    fn manager(&self, sink: Option<Arc<dyn CheckpointSink>>) -> CheckpointManager {
        CheckpointManager::new(CheckpointConfig {
            root: self.root.join("state"),
            session_id: "20261204-000000-0123456789abcdef".into(),
            project_abs: self.project.clone(),
            cwd: self.project.clone(),
            keep_on_exit: false,
            sink,
            git: None,
            clock: Some(Arc::new(|| 10)),
        })
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Default)]
struct Sink {
    warnings: Mutex<Vec<String>>,
    events: Mutex<Vec<CheckpointEvent>>,
}

impl CheckpointSink for Sink {
    fn warn(&self, msg: &str) {
        self.warnings.lock().unwrap().push(msg.to_owned());
    }

    fn on_checkpoint(&self, event: &CheckpointEvent) {
        self.events.lock().unwrap().push(event.clone());
    }
}

#[test]
fn snapshot_rejects_an_unverified_replacement_with_the_right_bytes() {
    let area = Area::new();
    let path = area.project.join("file");
    fs::write(&path, b"before").unwrap();
    let manager = area.manager(None);
    let pending = manager
        .snapshot_file(Path::new("file"), "edit", "one")
        .unwrap()
        .unwrap();
    fs::rename(&path, area.project.join("original")).unwrap();
    fs::write(&path, b"after").unwrap();

    assert!(matches!(
        manager.finalise_snapshot(pending, b"after"),
        Err(CheckpointError::InvalidTarget(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), b"after");
}

#[test]
fn checkpoint_case_alias_uses_the_same_path_history_after_reopening() {
    let area = Area::new();
    let parent = area.project.join("Workspace");
    fs::create_dir(&parent).unwrap();
    let original = parent.join("Note");
    fs::write(&original, b"original").unwrap();
    let alias = area.project.join("workspace").join("note");
    if !alias.exists() {
        // A case-sensitive filesystem has no alias at this path.
        return;
    }

    let manager = area.manager(None);
    let mut edit = manager
        .snapshot_file(&alias, "edit", "one")
        .unwrap()
        .unwrap();
    manager
        .write_snapshot_atomic(&mut edit, b"changed")
        .unwrap();
    manager.finalise_snapshot(edit, b"changed").unwrap();
    assert_eq!(
        manager.file_events().unwrap()[0].path,
        original.to_str().unwrap()
    );

    drop(
        manager
            .snapshot_file(&original, "edit", "two")
            .unwrap()
            .unwrap(),
    );
    let index = manager.file_checkpoint_dir().unwrap().join("index.jsonl");
    let mut rows: Vec<serde_json::Value> = fs::read_to_string(&index)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    rows.last_mut().unwrap()["path"] = serde_json::json!(alias.to_str().unwrap());
    let mut encoded = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut encoded, &row).unwrap();
        encoded.push(b'\n');
    }
    fs::write(index, encoded).unwrap();
    drop(manager);
    let reopened = area.manager(None);
    assert!(matches!(
        reopened.snapshot_file(&alias, "edit", "three"),
        Err(CheckpointError::MissingAfterSha(_))
    ));
    assert!(matches!(
        reopened
            .undo(UndoOptions {
                path: Some(alias),
                ..UndoOptions::default()
            })
            .error,
        Some(CheckpointError::MissingAfterSha(_))
    ));
    assert_eq!(reopened.file_events().unwrap().len(), 2);
    assert_eq!(fs::read(original).unwrap(), b"changed");
}

#[test]
fn snapshot_completes_a_verified_atomic_creation_and_edit() {
    let area = Area::new();
    let sink = Arc::new(Sink::default());
    let manager = area.manager(Some(sink.clone()));
    let path = area.project.join("file");
    let mut create = manager
        .snapshot_file(&path, "write", "create")
        .unwrap()
        .unwrap();
    manager
        .write_snapshot_atomic(&mut create, b"created")
        .unwrap();
    manager.finalise_snapshot(create, b"created").unwrap();

    let mut edit = manager
        .snapshot_file(&path, "edit", "edit")
        .unwrap()
        .unwrap();
    manager.write_snapshot_atomic(&mut edit, b"edited").unwrap();
    manager.finalise_snapshot(edit, b"edited").unwrap();

    let events = manager.file_events().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, FileEventKind::Create);
    assert_eq!(events[1].kind, FileEventKind::Edit);
    assert_eq!(events[0].after_sha, events[1].before_sha);
    assert_eq!(sink.events.lock().unwrap().len(), 2);
    assert_eq!(fs::read(path).unwrap(), b"edited");
}

#[test]
fn snapshot_exclusions_do_not_create_state() {
    let area = Area::new();
    let sink = Arc::new(Sink::default());
    let manager = area.manager(Some(sink.clone()));
    for target in [
        Path::new(".arbitrate/file"),
        Path::new("nested/.arbitrate/file"),
    ] {
        assert!(
            manager
                .snapshot_file(target, "write", "skip")
                .unwrap()
                .is_none()
        );
    }
    let external = area.root.join("outside");
    assert!(
        manager
            .snapshot_file(&external, "write", "skip")
            .unwrap()
            .is_none()
    );
    assert_eq!(sink.warnings.lock().unwrap().len(), 1);
    assert!(!area.root.join("state").exists());
    assert!(matches!(
        manager
            .undo(UndoOptions {
                path: Some(external),
                count: 1,
                force: true
            })
            .error,
        Some(CheckpointError::InvalidTarget(_))
    ));
}

#[test]
fn snapshot_cancel_requires_the_original_unchanged_file_and_correct_manager() {
    let area = Area::new();
    let path = area.project.join("file");
    fs::write(&path, b"original").unwrap();
    let manager = area.manager(None);
    let paused = manager
        .snapshot_file(&path, "edit", "cancel")
        .unwrap()
        .unwrap();
    manager.cancel_snapshot(paused).unwrap();
    assert!(manager.file_events().unwrap()[0].cancelled);

    let wrong = area.manager(None);
    let pending = manager
        .snapshot_file(&path, "edit", "wrong")
        .unwrap()
        .unwrap();
    assert!(matches!(
        wrong.cancel_snapshot(pending),
        Err(CheckpointError::InvalidSnapshot)
    ));
    assert!(!manager.file_events().unwrap()[1].cancelled);
}

#[cfg(unix)]
#[test]
fn snapshot_refuses_symlinks_and_non_directory_parents() {
    use std::os::unix::fs::symlink;
    let area = Area::new();
    let manager = area.manager(None);
    let outside = area.root.join("outside");
    fs::write(&outside, b"outside").unwrap();
    symlink(&outside, area.project.join("file")).unwrap();
    symlink(&area.root, area.project.join("parent")).unwrap();
    fs::write(area.project.join("regular"), b"x").unwrap();

    for path in ["file", "parent/outside", "regular/child"] {
        assert!(matches!(
            manager.snapshot_file(Path::new(path), "write", "invalid"),
            Err(CheckpointError::InvalidTarget(_))
        ));
    }
    assert_eq!(fs::read(outside).unwrap(), b"outside");
}

#[test]
fn snapshot_holds_project_lock_until_both_completion_and_cancellation() {
    use std::sync::mpsc;
    use std::time::Duration;

    let area = Area::new();
    let manager = area.manager(None);
    let other = area.manager(None);
    let path = area.project.join("file");
    fs::write(&path, b"before").unwrap();
    let pending = manager
        .snapshot_file(&path, "edit", "first")
        .unwrap()
        .unwrap();

    let (started_tx, started_rx) = mpsc::channel();
    let (acquired_tx, acquired_rx) = mpsc::channel();
    let (cancel_tx, cancel_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let shared_path = path.clone();
        scope.spawn(move || {
            started_tx.send(()).unwrap();
            let second = other
                .snapshot_file(&shared_path, "edit", "second")
                .unwrap()
                .unwrap();
            acquired_tx.send(()).unwrap();
            cancel_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            other.cancel_snapshot(second).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            acquired_rx.recv_timeout(Duration::from_millis(75)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        fs::write(&path, b"after").unwrap();
        manager.finalise_snapshot(pending, b"after").unwrap();
        acquired_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        cancel_tx.send(()).unwrap();
    });

    let events = manager.file_events().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].seq + 1, events[1].seq);
    assert_eq!(events[0].after_sha, events[1].before_sha);
    assert!(events[1].cancelled);
    assert!(
        manager
            .snapshot_file(&path, "edit", "third")
            .unwrap()
            .is_some()
    );
}

#[test]
fn binary_snapshot_omits_only_blob_for_the_binary_side() {
    let area = Area::new();
    let manager = area.manager(None);
    let path = area.project.join("file");
    fs::write(&path, b"text before").unwrap();
    let mut pending = manager
        .snapshot_file(&path, "write", "binary")
        .unwrap()
        .unwrap();
    manager
        .write_snapshot_atomic(&mut pending, b"\0binary")
        .unwrap();
    manager.finalise_snapshot(pending, b"\0binary").unwrap();

    let events = manager.file_events().unwrap();
    let event = &events[0];
    assert!(event.binary);
    let dir = manager.file_checkpoint_dir().unwrap().join("blobs/sha256");
    let blob = |sha: &str| dir.join(&sha[..2]).join(&sha[2..4]).join(&sha[4..]);
    assert_eq!(fs::read(blob(&event.before_sha)).unwrap(), b"text before");
    assert!(!blob(&event.after_sha).exists());
    assert!(matches!(
        manager
            .undo(UndoOptions {
                path: Some(path),
                count: 1,
                force: true
            })
            .error,
        Some(CheckpointError::BinaryFile(_))
    ));
}

#[cfg(windows)]
#[test]
fn windows_checkpoint_cleanup_removes_readonly_blob_and_retains_project_lock() {
    let area = Area::new();
    let manager = area.manager(None);
    let path = area.project.join("file");
    fs::write(&path, b"before").unwrap();
    let pending = manager
        .snapshot_file(&path, "edit", "one")
        .unwrap()
        .unwrap();
    fs::write(&path, b"after").unwrap();
    manager.finalise_snapshot(pending, b"after").unwrap();
    let before_sha = &manager.file_events().unwrap()[0].before_sha;
    let dir = manager.file_checkpoint_dir().unwrap();
    let blob = dir
        .join("blobs/sha256")
        .join(&before_sha[..2])
        .join(&before_sha[2..4])
        .join(&before_sha[4..]);
    let mut mode = fs::metadata(&blob).unwrap().permissions();
    mode.set_readonly(true);
    fs::set_permissions(&blob, mode).unwrap();

    manager.on_session_end();
    assert!(!dir.exists());
    let project_dir = manager.checkpoint_dir().unwrap();
    assert!(
        project_dir
            .ancestors()
            .nth(2)
            .unwrap()
            .join(".checkpoint.lock")
            .is_file()
    );
}

#[cfg(windows)]
#[test]
fn windows_snapshot_refuses_directory_and_file_reparse_points() {
    use std::os::windows::fs::{symlink_dir, symlink_file};

    let area = Area::new();
    let manager = area.manager(None);
    let outside = area.root.join("outside");
    fs::write(&outside, b"outside").unwrap();
    if let Err(err) = symlink_dir(&area.root, area.project.join("junction")) {
        if err.raw_os_error() == Some(1314) {
            eprintln!("runner cannot create a Windows directory symlink");
            return;
        }
        panic!("create Windows directory symlink: {err}");
    }
    symlink_file(&outside, area.project.join("link")).unwrap();
    for path in [Path::new("junction/outside"), Path::new("link")] {
        assert!(matches!(
            manager.snapshot_file(path, "edit", "reparse"),
            Err(CheckpointError::InvalidTarget(_))
        ));
    }
    assert_eq!(fs::read(outside).unwrap(), b"outside");
}

#[test]
fn snapshot_cancel_preserves_redoability_and_rejects_external_modification() {
    let area = Area::new();
    let manager = area.manager(None);
    let path = area.project.join("file.txt");

    let mut create = manager
        .snapshot_file(&path, "write", "create")
        .unwrap()
        .unwrap();
    manager.write_snapshot_atomic(&mut create, b"v1").unwrap();
    manager.finalise_snapshot(create, b"v1").unwrap();

    let mut edit = manager
        .snapshot_file(&path, "edit", "edit")
        .unwrap()
        .unwrap();
    manager.write_snapshot_atomic(&mut edit, b"v2").unwrap();
    manager.finalise_snapshot(edit, b"v2").unwrap();

    let undone = manager.undo(UndoOptions {
        path: Some(path.clone()),
        ..UndoOptions::default()
    });
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert_eq!(fs::read(&path).unwrap(), b"v1");

    let cancelled = manager
        .snapshot_file(&path, "edit", "cancel-keep-redo")
        .unwrap()
        .unwrap();
    manager.cancel_snapshot(cancelled).unwrap();

    let redone = manager.redo(RedoOptions {
        path: Some(path.clone()),
        ..RedoOptions::default()
    });
    assert!(redone.error.is_none(), "{:?}", redone.error);
    assert_eq!(redone.completed.len(), 1);
    assert_eq!(fs::read(&path).unwrap(), b"v2");

    let pending = manager
        .snapshot_file(&path, "edit", "external-before-cancel")
        .unwrap()
        .unwrap();
    fs::write(&path, b"external").unwrap();
    assert!(matches!(
        manager.cancel_snapshot(pending),
        Err(CheckpointError::ExternalModification {
            path: ref modified,
            op: "snapshot cancellation",
        }) if modified == &path
    ));

    let second = area.project.join("written.txt");
    fs::write(&second, b"before").unwrap();
    let mut started = manager
        .snapshot_file(&second, "edit", "write-started")
        .unwrap()
        .unwrap();
    manager
        .write_snapshot_atomic(&mut started, b"written")
        .unwrap();
    assert!(matches!(
        manager.cancel_snapshot(started),
        Err(CheckpointError::ExternalModification {
            path: ref modified,
            op: "snapshot cancellation",
        }) if modified == &second
    ));
}
