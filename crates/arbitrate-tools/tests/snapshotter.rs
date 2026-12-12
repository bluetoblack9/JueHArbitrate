use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use arbitrate_state::checkpoint::{
    CheckpointConfig, CheckpointError, CheckpointManager, FileEventKind, RedoOptions, UndoOptions,
    ZERO_SHA,
};
use arbitrate_tools::cancel::{CancelSource, ExecContext};
use arbitrate_tools::fsobserve::Store;
use arbitrate_tools::permission::{Policy, Preference, Workflow};
use arbitrate_tools::registry::Registry;
use arbitrate_tools::tools::{edit::EditFile, read::ReadFile, write::WriteFile};
use sha2::{Digest, Sha256};

struct Fixture {
    root: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "arbitrate-tool-snapshot-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir_all(root.join("project")).unwrap();
        let root = arbitrate_core::paths::normalize_canonical_path(&root.canonicalize().unwrap());
        let project = root.join("project");
        Self { root, project }
    }

    fn config(&self) -> CheckpointConfig {
        CheckpointConfig {
            root: self.root.join("state"),
            session_id: "20261212-120000-0123456789abcdef".into(),
            project_abs: self.project.clone(),
            cwd: self.project.clone(),
            keep_on_exit: true,
            sink: None,
            git: None,
            clock: None,
        }
    }

    fn manager(&self) -> Arc<CheckpointManager> {
        Arc::new(CheckpointManager::new(self.config()))
    }

    fn policy(&self) -> Arc<Policy> {
        Arc::new(Policy::new(&self.project, Preference::Yolo).unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn registry(manager: Option<Arc<CheckpointManager>>) -> Registry {
    let store = Arc::new(Store::new());
    let mut registry = Registry::new();
    registry
        .register(Arc::new(ReadFile::new(Arc::clone(&store), 50, 32_768)))
        .unwrap()
        .register(Arc::new(EditFile::new(Arc::clone(&store), manager.clone())))
        .unwrap()
        .register(Arc::new(WriteFile::new(store, manager)))
        .unwrap();
    registry
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn blob(manager: &CheckpointManager, sha: &str) -> PathBuf {
    manager
        .file_checkpoint_dir()
        .unwrap()
        .join("blobs/sha256")
        .join(&sha[..2])
        .join(&sha[2..4])
        .join(&sha[4..])
}

fn roundtrip(manager: &CheckpointManager, path: &Path, before: Option<&[u8]>, after: &[u8]) {
    let undo = manager.undo(UndoOptions {
        path: Some(path.into()),
        ..UndoOptions::default()
    });
    assert_eq!(undo.completed.len(), 1, "{undo:?}");
    assert!(undo.error.is_none(), "{undo:?}");
    if let Some(before) = before {
        assert_eq!(fs::read(path).unwrap(), before);
    } else {
        assert!(!path.exists());
    }
    let redo = manager.redo(RedoOptions {
        path: Some(path.into()),
        ..RedoOptions::default()
    });
    assert_eq!(redo.completed.len(), 1, "{redo:?}");
    assert!(redo.error.is_none(), "{redo:?}");
    assert_eq!(fs::read(path).unwrap(), after);
}

#[tokio::test]
async fn nested_write_and_existing_edit_record_complete_cas_and_survive_reopen() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let registry = registry(Some(Arc::clone(&manager)));
    let ctx = ExecContext::new(fx.policy());
    let created = fx.project.join("one/two/new.txt");
    let edited = fx.project.join("existing.txt");
    fs::write(&edited, b"alpha\r\nbravo\r\n").unwrap();

    let write = registry
        .dispatch(
            &ctx,
            "write",
            r#"{"path":"one/two/new.txt","content":"new bytes"}"#,
        )
        .await
        .unwrap();
    assert!(!write.contains("\nfile written"), "{write}");
    let edit = registry
        .dispatch(
            &ctx,
            "edit",
            r#"{"path":"existing.txt","old_string":"bravo","new_string":"B"}"#,
        )
        .await
        .unwrap();
    assert!(!edit.contains("\nfile written"), "{edit}");

    let events = manager.file_events().unwrap();
    assert_eq!(events.len(), 2);
    for ((tool, kind, before, after), event) in [
        (
            "write",
            FileEventKind::Create,
            None,
            b"new bytes".as_slice(),
        ),
        (
            "edit",
            FileEventKind::Edit,
            Some(b"alpha\r\nbravo\r\n".as_slice()),
            b"alpha\r\nB\r\n".as_slice(),
        ),
    ]
    .into_iter()
    .zip(&events)
    {
        assert_eq!(event.tool, tool);
        assert_eq!(event.kind, kind);
        assert!(event.tool_call_id.is_empty());
        assert!(!event.cancelled);
        assert_eq!(event.after_sha, digest(after));
        assert_eq!(fs::read(blob(&manager, &event.after_sha)).unwrap(), after);
        if let Some(before) = before {
            assert_eq!(event.before_sha, digest(before));
            assert_eq!(fs::read(blob(&manager, &event.before_sha)).unwrap(), before);
        } else {
            assert_eq!(event.before_sha, ZERO_SHA);
        }
    }

    drop(registry);
    drop(manager);
    let manager = fx.manager();
    roundtrip(&manager, &created, None, b"new bytes");
    roundtrip(
        &manager,
        &edited,
        Some(b"alpha\r\nbravo\r\n"),
        b"alpha\r\nB\r\n",
    );
}

#[tokio::test]
async fn denied_and_checkpoint_disabled_writes_create_no_state() {
    let fx = Fixture::new();
    let policy = fx.policy();
    let ctx = ExecContext::new(Arc::clone(&policy));
    let checkpointed = registry(Some(fx.manager()));
    let write = r#"{"path":"missing/nested/file","content":"new bytes"}"#;
    policy.set_workflow(Workflow::PlanAnalyze);
    assert!(
        checkpointed
            .dispatch(&ctx, "write", write)
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(!fx.project.join("missing").exists());
    assert!(!fx.config().root.exists());

    policy.set_workflow(Workflow::None);
    registry(None).dispatch(&ctx, "write", write).await.unwrap();
    assert_eq!(
        fs::read(fx.project.join("missing/nested/file")).unwrap(),
        b"new bytes"
    );
    assert!(!fx.config().root.exists());
}

#[tokio::test]
async fn cancellation_or_revocation_while_project_is_locked_creates_no_capture() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let holder = fx.manager();
    let existing = fx.project.join("holder");
    fs::write(&existing, b"unchanged").unwrap();
    for cancel in [true, false] {
        let held = holder
            .snapshot_file(&existing, "write", "lock-holder")
            .unwrap()
            .unwrap();
        let policy = fx.policy();
        let (source, signal) = CancelSource::new();
        let ctx = ExecContext::with_cancel(Arc::clone(&policy), signal);
        let registry = registry(Some(Arc::clone(&manager)));
        let mut dispatch = Box::pin(registry.dispatch(
            &ctx,
            "write",
            r#"{"path":"blocked/nested/file","content":"must not appear"}"#,
        ));
        let blocked = tokio::time::timeout(Duration::from_millis(75), &mut dispatch).await;
        if cancel {
            source.cancel();
        } else {
            policy.set_workflow(Workflow::PlanAnalyze);
        }
        holder.cancel_snapshot(held).unwrap();

        assert!(
            blocked.is_err(),
            "write returned with the lock held: {blocked:?}"
        );
        let error = tokio::time::timeout(Duration::from_secs(5), dispatch)
            .await
            .unwrap()
            .unwrap_err();
        assert!(
            if cancel {
                error.is_cancelled()
            } else {
                error.is_denied()
            },
            "{error}"
        );
        assert!(!fx.project.join("blocked").exists());
    }
    let events = manager.file_events().unwrap();
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .all(|event| event.cancelled && event.tool_call_id == "lock-holder")
    );
}

#[tokio::test]
async fn edit_rejects_same_file_changed_after_preview_while_waiting_for_capture() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let holder = fx.manager();
    let target = fx.project.join("file");
    let held_path = fx.project.join("holder");
    fs::write(&target, b"original").unwrap();
    fs::write(&held_path, b"lock fixture").unwrap();
    let held = holder
        .snapshot_file(&held_path, "write", "lock-holder")
        .unwrap()
        .unwrap();
    let ctx = ExecContext::new(fx.policy());
    let registry = registry(Some(Arc::clone(&manager)));
    let mut dispatch = Box::pin(registry.dispatch(
        &ctx,
        "edit",
        r#"{"path":"file","old_string":"original","new_string":"edited"}"#,
    ));
    let blocked = tokio::time::timeout(Duration::from_millis(75), &mut dispatch).await;
    fs::write(&target, b"modified").unwrap();
    holder.cancel_snapshot(held).unwrap();

    assert!(
        blocked.is_err(),
        "edit returned with the lock held: {blocked:?}"
    );
    let error = tokio::time::timeout(Duration::from_secs(5), dispatch)
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("checkpoint capture after edit preview"),
        "{error}"
    );
    assert_eq!(fs::read(&target).unwrap(), b"modified");
    let events = manager.file_events().unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].cancelled);
}

#[tokio::test]
async fn cas_recording_failure_warns_after_verified_edit_and_leaves_no_pending_row() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let target = fx.project.join("file");
    fs::write(&target, b"before").unwrap();
    let blob_dir = blob(&manager, &digest(b"before"))
        .parent()
        .unwrap()
        .to_owned();
    fs::create_dir_all(blob_dir.parent().unwrap()).unwrap();
    fs::write(&blob_dir, b"fixture blocker").unwrap();
    let ctx = ExecContext::new(fx.policy());
    let registry = registry(Some(Arc::clone(&manager)));

    let result = registry
        .dispatch(
            &ctx,
            "edit",
            r#"{"path":"file","old_string":"before","new_string":"after"}"#,
        )
        .await
        .unwrap();
    assert!(
        result.contains("file written without a checkpoint"),
        "{result}"
    );
    assert_eq!(fs::read(&target).unwrap(), b"after");
    assert!(manager.file_events().unwrap().is_empty());
}

#[tokio::test]
async fn cas_finalisation_failure_reports_file_written_and_preserves_pending_record() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let blob_dir = blob(&manager, &digest(b"created"))
        .parent()
        .unwrap()
        .to_owned();
    fs::create_dir_all(blob_dir.parent().unwrap()).unwrap();
    fs::write(&blob_dir, b"fixture blocker").unwrap();
    let ctx = ExecContext::new(fx.policy());
    let registry = registry(Some(Arc::clone(&manager)));

    let result = registry
        .dispatch(&ctx, "write", r#"{"path":"file","content":"created"}"#)
        .await
        .unwrap();
    assert!(
        result.contains("file written; checkpoint incomplete"),
        "{result}"
    );
    let target = fx.project.join("file");
    assert_eq!(fs::read(&target).unwrap(), b"created");
    drop(registry);
    drop(manager);

    let manager = fx.manager();
    let events = manager.file_events().unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].after_sha.is_empty());
    assert!(!events[0].cancelled);
    assert!(matches!(
        manager
            .undo(UndoOptions {
                path: Some(target),
                ..UndoOptions::default()
            })
            .error,
        Some(CheckpointError::MissingAfterSha { .. })
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn refused_exclusive_create_cancels_capture_and_allows_retry() {
    use std::os::unix::fs::PermissionsExt;

    // Root can create files regardless of the directory's write mode.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let fx = Fixture::new();
    let parent = fx.project.join("parent");
    fs::create_dir(&parent).unwrap();
    let permissions = fs::metadata(&parent).unwrap().permissions();
    let mut config = fx.config();
    let clock_parent = parent.clone();
    let clock_calls = AtomicUsize::new(0);
    config.clock = Some(Arc::new(move || {
        if clock_calls.fetch_add(1, Ordering::Relaxed) == 0 {
            fs::set_permissions(&clock_parent, fs::Permissions::from_mode(0o500)).unwrap();
        }
        1
    }));
    let manager = Arc::new(CheckpointManager::new(config));
    let registry = registry(Some(Arc::clone(&manager)));
    let ctx = ExecContext::new(fx.policy());
    let args = r#"{"path":"parent/file","content":"created"}"#;

    let result = registry.dispatch(&ctx, "write", args).await;
    fs::set_permissions(&parent, permissions).unwrap();
    assert!(result.unwrap_err().is_denied());
    assert!(!parent.join("file").exists());
    let events = manager.file_events().unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].cancelled, "refused create left a pending capture");

    registry.dispatch(&ctx, "write", args).await.unwrap();
    assert_eq!(fs::read(parent.join("file")).unwrap(), b"created");
    assert_eq!(
        manager.file_events().unwrap()[1].after_sha,
        digest(b"created")
    );
}
