use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use arbitrate_core::paths::normalize_canonical_path;
use arbitrate_state::checkpoint::{
    CheckpointConfig, CheckpointError, CheckpointManager, CheckpointSink, FileEvent, FileEventKind,
    RedoOptions, SCHEMA_VERSION, UndoOptions, ZERO_SHA,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[path = "checkpoint/git_cases.rs"]
mod git_cases;
#[path = "checkpoint/target_cases.rs"]
mod target_cases;

#[cfg(unix)]
#[test]
fn completed_exclusive_create_survives_reopen_undo_and_redo() {
    use arbitrate_state::checkpoint::{SnapshotBinding, SnapshotCapture};
    use std::fs::{File, OpenOptions};
    use std::io::Write;

    let fixture = FileFixture::new();
    let path = fixture.project.join("nested/new.txt");
    let parent = path.parent().unwrap();
    let manager = fixture.manager();
    let capture = manager
        .capture_for_write(
            &path,
            "write",
            "",
            || true,
            || {
                fs::create_dir(parent)?;
                Ok(SnapshotBinding {
                    parent: File::open(parent)?,
                    existing: None,
                    preview: None,
                })
            },
        )
        .unwrap();
    let SnapshotCapture::Recorded(pending) = capture else {
        panic!("new file must be recorded")
    };
    let mut created = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    created.write_all(b"created").unwrap();
    manager
        .finalise_created_snapshot(pending, &created, b"created")
        .unwrap();
    drop(created);
    let manager = fixture.manager();
    manager.undo(UndoOptions::default());
    assert!(!path.exists());
    manager.redo(RedoOptions::default());
    assert_eq!(fs::read(&path).unwrap(), b"created");
}

struct FileFixture {
    base: PathBuf,
    project: PathBuf,
}

impl FileFixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "arbitrate-file-checkpoint-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(base.join("project")).unwrap();
        let base = normalize_canonical_path(&fs::canonicalize(base).unwrap());
        let project = base.join("project");
        Self { base, project }
    }

    fn config(&self) -> CheckpointConfig {
        CheckpointConfig {
            root: self.base.join("state"),
            session_id: "20261204-120000-0123456789abcdef".into(),
            project_abs: self.project.clone(),
            cwd: self.project.clone(),
            keep_on_exit: true,
            sink: None,
            git: None,
            clock: None,
        }
    }

    fn manager(&self) -> CheckpointManager {
        CheckpointManager::new(self.config())
    }

    fn dir(&self) -> PathBuf {
        self.manager().file_checkpoint_dir().unwrap()
    }

    fn index(&self) -> PathBuf {
        self.dir().join("index.jsonl")
    }

    fn pending(&self) -> PathBuf {
        self.dir().join("restore-pending.json")
    }

    fn blob(&self, content: &[u8]) -> PathBuf {
        let sha = digest(content);
        self.dir()
            .join("blobs/sha256")
            .join(&sha[..2])
            .join(&sha[2..4])
            .join(&sha[4..])
    }

    fn seed(&self, file: &Path, seq: u64, before: Option<&[u8]>, after: &[u8]) -> FileEvent {
        for content in before.into_iter().chain(std::iter::once(after)) {
            let path = self.blob(content);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        FileEvent {
            schema_version: SCHEMA_VERSION,
            seq,
            path: file.to_str().unwrap().into(),
            before_sha: before.map_or_else(|| ZERO_SHA.into(), digest),
            after_sha: digest(after),
            binary: false,
            created_at: 10,
            kind: if before.is_some() {
                FileEventKind::Edit
            } else {
                FileEventKind::Create
            },
            undo_of: None,
            tool: "write".into(),
            tool_call_id: String::new(),
            cancelled: false,
            before_mode: None,
            after_mode: None,
        }
    }

    fn write_rows(&self, rows: &[FileEvent]) {
        self.write_values(&rows.iter().map(|row| json!(row)).collect::<Vec<_>>());
    }

    fn write_values(&self, rows: &[Value]) {
        fs::create_dir_all(self.dir()).unwrap();
        let mut data = Vec::new();
        for row in rows {
            serde_json::to_writer(&mut data, row).unwrap();
            data.push(b'\n');
        }
        fs::write(self.index(), data).unwrap();
    }
}

impl Drop for FileFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn mode(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(fs::metadata(path).unwrap().permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn undo_opts(path: &Path) -> UndoOptions {
    UndoOptions {
        path: Some(path.to_owned()),
        ..UndoOptions::default()
    }
}

fn redo_opts(path: &Path) -> RedoOptions {
    RedoOptions {
        path: Some(path.to_owned()),
        ..RedoOptions::default()
    }
}

#[test]
fn file_cas_undo_redo_roundtrip_and_new_write_truncates_redo_across_reload() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let m = fx.manager();
    let ab = fx.seed(&path, 1, Some(b"A"), b"B");
    let bc = fx.seed(&path, 2, Some(b"B"), b"C");
    fx.write_rows(&[ab, bc]);
    fs::write(&path, b"C").unwrap();

    assert!(m.undo(undo_opts(&path)).error.is_none());
    assert_eq!(fs::read(&path).unwrap(), b"B");
    assert!(m.redo(redo_opts(&path)).error.is_none());
    assert_eq!(fs::read(&path).unwrap(), b"C");
    assert!(m.undo(undo_opts(&path)).error.is_none());
    assert_eq!(fs::read(&path).unwrap(), b"B");

    let mut capture = m.snapshot_file(&path, "write", "write-D").unwrap().unwrap();
    m.write_snapshot_atomic(&mut capture, b"D").unwrap();
    m.finalise_snapshot(capture, b"D").unwrap();
    drop(m);

    let m = fx.manager();
    let undos = m.undo(UndoOptions {
        count: 2,
        ..undo_opts(&path)
    });
    assert!(undos.error.is_none(), "{:?}", undos.error);
    assert_eq!(
        undos
            .completed
            .iter()
            .map(|r| r.event.seq)
            .collect::<Vec<_>>(),
        [6, 1]
    );
    assert_eq!(fs::read(&path).unwrap(), b"A");
    let redos = m.redo(RedoOptions {
        count: 3,
        ..redo_opts(&path)
    });
    assert_eq!(
        redos
            .completed
            .iter()
            .map(|r| r.event.seq)
            .collect::<Vec<_>>(),
        [1, 6],
        "redo candidates must exclude discarded B → C"
    );
    assert!(matches!(redos.error, Some(CheckpointError::NoRedoable(_))));
    assert_eq!(fs::read(&path).unwrap(), b"D");
    assert_eq!(m.file_events().unwrap()[1].seq, 2);
}

#[test]
fn file_cas_recovers_after_index_publish_failure() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    fx.write_rows(&[fx.seed(&path, 1, Some(b"A"), b"B")]);
    fs::write(&path, b"B").unwrap();
    let index = fx.index();
    let backup = index.with_extension("backup");
    let mut cfg = fx.config();
    cfg.clock = Some(Arc::new({
        let (index, backup) = (index.clone(), backup.clone());
        let blocked = AtomicBool::new(false);
        move || {
            if !blocked.swap(true, Ordering::SeqCst) {
                fs::rename(&index, &backup).unwrap();
                fs::create_dir(&index).unwrap();
            }
            11
        }
    }));
    let failed = CheckpointManager::new(cfg).undo(undo_opts(&path));
    assert!(failed.completed.is_empty());
    assert!(
        matches!(failed.error, Some(CheckpointError::Io(_))),
        "{:?}",
        failed.error
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        b"A",
        "workspace publish must precede index publish"
    );

    fs::remove_dir(&index).unwrap();
    fs::rename(backup, index).unwrap();
    let m = fx.manager();
    let query = m.file_events();
    let redo = m.redo(redo_opts(&path));
    assert!(
        redo.error.is_none(),
        "restart must publish the missing undo audit: {:?}",
        redo.error
    );
    assert!(matches!(query, Err(CheckpointError::RecoveryRequired(_))));
    assert_eq!(redo.completed.len(), 1);
    assert_eq!(fs::read(&path).unwrap(), b"B");
    let rows = fx.manager().file_events().unwrap();
    assert_eq!(
        rows.iter().map(|row| row.kind).collect::<Vec<_>>(),
        [
            FileEventKind::Edit,
            FileEventKind::Undo,
            FileEventKind::Redo
        ]
    );
    assert!(!fx.pending().exists());
}

#[test]
fn file_cas_does_not_recover_a_restore_rejected_before_publication() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let original = fx.seed(&path, 1, Some(b"A"), b"B");
    fx.write_rows(std::slice::from_ref(&original));
    fs::write(&path, b"B").unwrap();
    let mut cfg = fx.config();
    cfg.clock = Some(Arc::new({
        let path = path.clone();
        move || {
            fs::rename(&path, path.with_extension("original")).unwrap();
            fs::write(&path, b"A").unwrap();
            11
        }
    }));
    let failed = CheckpointManager::new(cfg).undo(undo_opts(&path));
    assert!(matches!(
        failed.error,
        Some(CheckpointError::InvalidTarget(_))
    ));
    assert!(failed.completed.is_empty());

    let reopened = fx.manager();
    assert!(matches!(
        reopened.redo(redo_opts(&path)).error,
        Some(CheckpointError::NoRedoable(_))
    ));
    assert_eq!(reopened.file_events().unwrap(), [original]);
    assert_eq!(fs::read(&path).unwrap(), b"A");
}

#[test]
fn file_cas_rejects_an_invalid_explicit_target_before_recovering_another_file() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let original = fx.seed(&path, 1, Some(b"A"), b"B");
    fx.write_rows(std::slice::from_ref(&original));
    fs::write(&path, b"A").unwrap();
    let pending = undo_intent(&original, b"B", mode(&path)).to_string();
    fs::write(fx.pending(), &pending).unwrap();
    let index = fs::read(fx.index()).unwrap();
    let outside = fx.base.join("outside");

    let manager = fx.manager();
    assert!(matches!(
        manager.undo(undo_opts(&outside)).error,
        Some(CheckpointError::InvalidTarget(_))
    ));
    assert!(matches!(
        manager.redo(redo_opts(&outside)).error,
        Some(CheckpointError::InvalidTarget(_))
    ));
    assert_eq!(fs::read(fx.pending()).unwrap(), pending.as_bytes());
    assert_eq!(fs::read(fx.index()).unwrap(), index);
    assert_eq!(fs::read(path).unwrap(), b"A");
}

#[cfg(unix)]
#[test]
fn file_cas_does_not_resolve_legacy_history_through_a_symlinked_ancestor() {
    use std::os::unix::fs::symlink;

    let fx = FileFixture::new();
    let parent = fx.project.join("other/deep");
    fs::create_dir_all(&parent).unwrap();
    let path = parent.join("note");
    let original = fx.seed(&path, 1, Some(b"A"), b"B");
    fs::write(&path, b"B").unwrap();
    symlink(fx.project.join("other"), fx.project.join("old")).unwrap();

    let mut unrelated = original.clone();
    unrelated.seq = 2;
    unrelated.path = fx.project.join("old/deep/note").to_str().unwrap().into();
    unrelated.after_sha.clear();
    fx.write_rows(&[original.clone(), unrelated]);

    let undone = fx.manager().undo(undo_opts(&path));
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert_eq!(undone.completed.len(), 1);
    assert_eq!(fs::read(path).unwrap(), b"A");
}

#[test]
fn file_cas_incomplete_capture_survives_reload_and_keep_on_exit() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let separate = fx.project.join("other");
    fs::write(&path, b"B").unwrap();
    fs::write(&separate, b"Z").unwrap();
    fx.write_rows(&[
        fx.seed(&path, 1, Some(b"A"), b"B"),
        fx.seed(&separate, 2, Some(b"Y"), b"Z"),
    ]);
    let m = fx.manager();
    assert!(m.undo(undo_opts(&path)).error.is_none());
    let capture = m.snapshot_file(&path, "write", "call-1").unwrap().unwrap();
    drop(capture);
    drop(m);

    let m = fx.manager();
    let old_index = fs::read(fx.index()).unwrap();
    for force in [false, true] {
        assert!(matches!(
            m.undo(UndoOptions {
                force,
                ..undo_opts(&path)
            })
            .error,
            Some(CheckpointError::MissingAfterSha(_))
        ));
        assert!(matches!(
            m.redo(RedoOptions {
                force,
                ..redo_opts(&path)
            })
            .error,
            Some(CheckpointError::MissingAfterSha(_))
        ));
    }
    assert!(matches!(
        m.undo(UndoOptions::default()).error,
        Some(CheckpointError::MissingAfterSha(_))
    ));
    assert!(matches!(
        m.redo(RedoOptions::default()).error,
        Some(CheckpointError::MissingAfterSha(_))
    ));
    assert_eq!(old_index, fs::read(fx.index()).unwrap());
    assert_eq!(b"A", fs::read(&path).unwrap().as_slice());
    assert!(matches!(
        m.snapshot_file(&path, "write", "call-2"),
        Err(CheckpointError::MissingAfterSha(_))
    ));
    assert!(m.undo(undo_opts(&separate)).error.is_none());
    assert_eq!(fs::read(&separate).unwrap(), b"Y");
    m.on_session_end();
    assert!(matches!(
        fx.manager().snapshot_file(&path, "write", "call-3"),
        Err(CheckpointError::MissingAfterSha(_))
    ));
    let mut cfg = fx.config();
    cfg.keep_on_exit = false;
    CheckpointManager::new(cfg).on_session_end();
    assert!(
        fx.manager()
            .snapshot_file(&path, "write", "call-4")
            .unwrap()
            .is_some()
    );
}

#[test]
fn file_cas_missing_digest_keys_are_corrupt_and_explicit_empty_is_pending() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let row = json!(fx.seed(&path, 1, Some(b"A"), b"B"));
    let m = fx.manager();
    for key in ["before_sha", "after_sha"] {
        let mut row = row.clone();
        row.as_object_mut().unwrap().remove(key);
        fx.write_values(&[row]);
        assert!(matches!(
            m.undo(undo_opts(&path)).error,
            Some(CheckpointError::CorruptJson { line: 1, .. })
        ));
    }
    let mut row = row;
    row["after_sha"] = json!("");
    fx.write_values(&[row]);
    assert!(matches!(
        m.undo(undo_opts(&path)).error,
        Some(CheckpointError::MissingAfterSha(_))
    ));
}

fn undo_intent(original: &FileEvent, before: &[u8], mode: Option<u32>) -> Value {
    let after = if original.before_sha == ZERO_SHA {
        json!({"exists": false, "sha256": null, "mode": null})
    } else {
        json!({"exists": true, "sha256": original.before_sha, "mode": mode})
    };
    json!({
        "schema_version": 1,
        "target_seq": original.seq,
        "audit_event": {
            "schema_version": 1,
            "seq": original.seq + 1,
            "path": original.path,
            "before_sha": digest(before),
            "after_sha": original.before_sha,
            "kind": "undo",
            "undo_of": original.seq,
            "created_at": 11,
            "before_mode": mode,
            "after_mode": after["mode"],
        },
        "before_state": {"exists": true, "sha256": digest(before), "mode": mode},
        "after_state": after,
    })
}

fn assert_recovery_refused(fx: &FileFixture, path: &Path, intent: &str) {
    let index_before = fs::read(fx.index()).unwrap();
    let original_blob = fx.blob(b"A");
    let blob_before = fs::read(&original_blob).unwrap();
    let workspace_before = fs::read(path).unwrap();
    fs::write(fx.pending(), intent).unwrap();
    let outcome = fx.manager().undo(UndoOptions {
        force: true,
        ..undo_opts(path)
    });
    assert!(outcome.completed.is_empty());
    assert!(
        matches!(outcome.error, Some(CheckpointError::RecoveryRequired(_))),
        "intent was accepted or returned wrong error: {intent} -> {:?}",
        outcome.error
    );
    assert_eq!(fs::read_to_string(fx.pending()).unwrap(), intent);
    assert_eq!(fs::read(path).unwrap(), workspace_before);
    assert_eq!(fs::read(fx.index()).unwrap(), index_before);
    assert_eq!(fs::read(original_blob).unwrap(), blob_before);
}

#[test]
fn file_cas_intent_requires_explicit_nullable_keys_and_object_shapes() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let original = fx.seed(&path, 1, Some(b"A"), b"B");
    fx.write_rows(std::slice::from_ref(&original));
    fs::write(&path, b"A").unwrap();
    let intent = undo_intent(&original, b"B", mode(&path));

    for state in ["before_state", "after_state"] {
        for key in ["sha256", "mode"] {
            let mut bad = intent.clone();
            bad[state].as_object_mut().unwrap().remove(key);
            assert_recovery_refused(&fx, &path, &bad.to_string());
        }
        let mut bad = intent.clone();
        let fields = &intent[state];
        bad[state] = json!([fields["exists"], fields["sha256"], fields["mode"]]);
        assert_recovery_refused(&fx, &path, &bad.to_string());
        let mut bad = intent.clone();
        bad[state]["extra"] = json!(true);
        assert_recovery_refused(&fx, &path, &bad.to_string());
    }

    let audit = &intent["audit_event"];
    let mut bad = intent.clone();
    bad["audit_event"] = json!([
        audit["schema_version"],
        audit["seq"],
        audit["path"],
        audit["before_sha"],
        audit["after_sha"],
        false,
        audit["created_at"],
        audit["kind"],
        audit["undo_of"],
        "",
        "",
        false,
        audit["before_mode"],
        audit["after_mode"],
    ]);
    assert_recovery_refused(&fx, &path, &bad.to_string());
    let outer_array = json!([
        intent["schema_version"],
        intent["target_seq"],
        intent["audit_event"],
        intent["before_state"],
        intent["after_state"],
    ]);
    assert_recovery_refused(&fx, &path, &outer_array.to_string());
    let mut extra = intent.clone();
    extra["extra"] = json!(true);
    assert_recovery_refused(&fx, &path, &extra.to_string());
}

#[test]
fn file_cas_intent_rejects_raw_duplicate_keys_and_trailing_values() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let original = fx.seed(&path, 1, Some(b"A"), b"B");
    fx.write_rows(std::slice::from_ref(&original));
    fs::write(&path, b"A").unwrap();
    let raw = undo_intent(&original, b"B", mode(&path)).to_string();
    for (pattern, duplicate) in [
        ("\"target_seq\":1", "\"target_seq\":1,\"target_seq\":1"),
        ("\"before_state\":{", "\"before_state\":{\"exists\":true,"),
        ("\"after_state\":{", "\"after_state\":{\"exists\":true,"),
        ("\"audit_event\":{", "\"audit_event\":{\"seq\":2,"),
    ] {
        let replaced = raw.replacen(pattern, duplicate, 1);
        assert_ne!(raw, replaced);
        assert_recovery_refused(&fx, &path, &replaced);
    }
    assert_recovery_refused(&fx, &path, &format!("{raw}\n{{}}"));
}

#[test]
fn file_cas_intent_checks_sequence_direction_path_and_state_before_recovery() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let original = fx.seed(&path, 1, Some(b"A"), b"B");
    fx.write_rows(std::slice::from_ref(&original));
    fs::write(&path, b"A").unwrap();
    let intent = undo_intent(&original, b"B", mode(&path));
    let cases = [
        ("target_seq", json!(10)),
        ("audit_event.path", json!(fx.project.join("other"))),
        ("audit_event.kind", json!("redo")),
        ("audit_event.undo_of", json!(10)),
        ("audit_event.seq", json!(3)),
        ("audit_event.after_sha", json!(digest(b"X"))),
        ("audit_event.before_mode", json!(0o777)),
        ("audit_event.cancelled", json!(true)),
    ];
    for (key, value) in cases {
        let mut bad = intent.clone();
        if let Some((parent, child)) = key.split_once('.') {
            bad[parent][child] = value;
        } else {
            bad[key] = value;
        }
        assert_recovery_refused(&fx, &path, &bad.to_string());
    }
    // The audit, intent and workspace all agree on an end state absent from history.
    let mut bad = intent.clone();
    bad["audit_event"]["after_sha"] = json!(digest(b"X"));
    bad["after_state"]["sha256"] = json!(digest(b"X"));
    fs::write(&path, b"X").unwrap();
    assert_recovery_refused(&fx, &path, &bad.to_string());
    fs::write(&path, b"A").unwrap();

    let mut other = intent["audit_event"].clone();
    other["created_at"] = json!(19);
    fx.write_values(&[json!(original), other]);
    assert_recovery_refused(&fx, &path, &intent.to_string());
}

#[test]
fn file_cas_recovery_handles_workspace_before_after_and_third_state() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let original = fx.seed(&path, 1, Some(b"A"), b"B");
    fs::write(&path, b"B").unwrap();
    let intent = undo_intent(&original, b"B", mode(&path));

    // Start state means the original restore did not publish the workspace.
    fx.write_rows(std::slice::from_ref(&original));
    fs::write(fx.pending(), intent.to_string()).unwrap();
    let m = fx.manager();
    let result = m.undo(undo_opts(&path));
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.completed.len(), 1);
    assert_eq!(fs::read(&path).unwrap(), b"A");
    assert_eq!(m.file_events().unwrap().len(), 2);
    assert!(!fx.pending().exists());

    // End state and identical final audit mean the previous operation completed.
    fx.write_values(&[json!(original), intent["audit_event"].clone()]);
    fs::write(fx.pending(), intent.to_string()).unwrap();
    let result = fx.manager().redo(redo_opts(&path));
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(fs::read(&path).unwrap(), b"B");
    assert_eq!(m.file_events().unwrap().len(), 3);
    assert!(!fx.pending().exists());

    // A third workspace state is a conflict even when the next operation is forced.
    fx.write_rows(&[original]);
    fs::write(&path, b"outside").unwrap();
    assert_recovery_refused(&fx, &path, &intent.to_string());
}

#[test]
fn file_cas_create_roundtrip_recovers_explicit_absent_states() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    fs::write(&path, b"B").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&fx.project, fs::Permissions::from_mode(0o751)).unwrap();
    }
    let parent_mode = mode(&fx.project);
    let mut original = fx.seed(&path, 1, None, b"B");
    original.after_mode = mode(&path);
    let mut intent = undo_intent(&original, b"B", original.after_mode);
    fx.write_rows(std::slice::from_ref(&original));
    fs::remove_file(&path).unwrap();
    fs::write(fx.pending(), intent.to_string()).unwrap();

    // Opening for Undo replays the already completed delete and sees no candidate.
    let m = fx.manager();
    assert!(matches!(
        m.undo(undo_opts(&path)).error,
        Some(CheckpointError::NoUndoable(_))
    ));
    assert!(!path.exists());
    assert_eq!(m.file_events().unwrap().len(), 2);

    let before = intent["before_state"].take();
    let after = intent["after_state"].take();
    intent["before_state"] = after;
    intent["after_state"] = before;
    let audit = &mut intent["audit_event"];
    audit["seq"] = json!(3);
    audit["kind"] = json!("redo");
    audit["before_sha"] = json!(ZERO_SHA);
    audit["after_sha"] = json!(original.after_sha);
    audit["before_mode"] = Value::Null;
    audit["after_mode"] = json!(original.after_mode);
    fs::write(fx.pending(), intent.to_string()).unwrap();

    // Opening for Redo clears the uncommitted intent and recreates the file once.
    let result = fx.manager().redo(redo_opts(&path));
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.completed.len(), 1);
    assert_eq!(fs::read(&path).unwrap(), b"B");
    assert_eq!(mode(&path), original.after_mode);
    assert_eq!(mode(&fx.project), parent_mode);
    assert_eq!(m.file_events().unwrap().len(), 3);
}

#[cfg(unix)]
#[test]
fn file_cas_force_recovery_records_actual_permissions_and_content() {
    use std::os::unix::fs::PermissionsExt;

    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let mut original = fx.seed(&path, 1, Some(b"A"), b"B");
    original.before_mode = Some(0o600);
    original.after_mode = Some(0o644);
    fx.write_rows(&[original]);
    fs::write(&path, b"outside").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        fx.manager().undo(undo_opts(&path)).error,
        Some(CheckpointError::ExternalModification { op: "undo", .. })
    ));

    let index = fx.index();
    let backup = index.with_extension("backup");
    let mut cfg = fx.config();
    cfg.clock = Some(Arc::new({
        let (index, backup) = (index.clone(), backup.clone());
        move || {
            fs::rename(&index, &backup).unwrap();
            fs::create_dir(&index).unwrap();
            11
        }
    }));
    let failed = CheckpointManager::new(cfg).undo(UndoOptions {
        force: true,
        ..undo_opts(&path)
    });
    assert!(matches!(failed.error, Some(CheckpointError::Io(_))));
    assert!(failed.completed.is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"A");
    assert_eq!(mode(&path), Some(0o755));
    let raw: Value = serde_json::from_slice(&fs::read(fx.pending()).unwrap()).unwrap();
    assert_eq!(
        raw["before_state"],
        json!({
            "exists": true, "sha256": digest(b"outside"), "mode": 0o755,
        })
    );
    assert_eq!(raw["after_state"]["mode"], json!(0o755));

    fs::remove_dir(&index).unwrap();
    fs::rename(backup, index).unwrap();
    let m = fx.manager();
    let redo = m.redo(redo_opts(&path));
    assert!(redo.error.is_none(), "{:?}", redo.error);
    assert_eq!(mode(&path), Some(0o755));
    let rows = m.file_events().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].before_sha, digest(b"outside"));
    assert_eq!(rows[1].before_mode, Some(0o755));
    assert_eq!(rows[1].after_mode, Some(0o755));
}

#[cfg(unix)]
#[test]
fn file_cas_default_recreation_mode_recovers_with_umask() {
    const CHILD_ENV: &str = "ARBITRATE_FILE_CAS_UMASK_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "file_cas_default_recreation_mode_recovers_with_umask",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "subprocess failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let original = fx.seed(&path, 1, None, b"B");
    fs::write(&path, b"B").unwrap();
    fx.write_rows(&[original]);
    assert!(fx.manager().undo(undo_opts(&path)).error.is_none());

    // This test is the sole test selected in its own process.
    unsafe { libc::umask(0o077) };
    let index = fx.index();
    let backup = index.with_extension("backup");
    let mut cfg = fx.config();
    cfg.clock = Some(Arc::new({
        let (index, backup) = (index.clone(), backup.clone());
        move || {
            fs::rename(&index, &backup).unwrap();
            fs::create_dir(&index).unwrap();
            11
        }
    }));
    let failed = CheckpointManager::new(cfg).redo(redo_opts(&path));
    assert!(matches!(failed.error, Some(CheckpointError::Io(_))));
    assert_eq!(mode(&path), Some(0o600));
    let raw: Value = serde_json::from_slice(&fs::read(fx.pending()).unwrap()).unwrap();
    assert_eq!(raw["after_state"]["mode"], json!(0o600));
    fs::remove_dir(&index).unwrap();
    fs::rename(backup, index).unwrap();
    let m = fx.manager();
    assert!(m.undo(undo_opts(&path)).error.is_none());
    assert!(!path.exists());
    let rows = m.file_events().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[2].after_mode, Some(0o600));
}

#[test]
fn file_cas_missing_and_corrupt_blobs_and_binary_fail_before_publish() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let mut original = fx.seed(&path, 1, Some(b"A"), b"B");
    fs::write(&path, b"B").unwrap();
    fx.write_rows(std::slice::from_ref(&original));
    fs::remove_file(fx.blob(b"A")).unwrap();
    let m = fx.manager();
    for corrupt in [false, true] {
        if corrupt {
            fs::write(fx.blob(b"A"), b"corrupt").unwrap();
        }
        let undo = m.undo(UndoOptions {
            force: true,
            ..undo_opts(&path)
        });
        assert!(
            matches!(undo.error, Some(CheckpointError::MissingBlob { ref sha, .. }) if sha == &digest(b"A"))
        );
        assert!(undo.completed.is_empty());
        assert_eq!(fs::read(&path).unwrap(), b"B");
        assert!(!fx.pending().exists());
        assert_eq!(m.file_events().unwrap().len(), 1);
    }

    original.binary = true;
    fx.write_rows(&[original]);
    let undo = m.undo(UndoOptions {
        force: true,
        ..undo_opts(&path)
    });
    assert!(matches!(undo.error, Some(CheckpointError::BinaryFile(_))));
    assert_eq!(fs::read(&path).unwrap(), b"B");
    assert!(!fx.pending().exists());
}

#[test]
fn file_cas_replay_rejects_duplicate_and_discarded_transitions() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let original = fx.seed(&path, 1, Some(b"A"), b"B");
    fs::write(&path, b"A").unwrap();
    let mut audit = undo_intent(&original, b"B", mode(&path))["audit_event"].clone();
    let first_audit = audit.clone();
    audit["seq"] = json!(3);
    fx.write_values(&[json!(original), first_audit.clone(), audit]);
    assert!(matches!(
        fx.manager().file_events(),
        Err(CheckpointError::CorruptJson { line: 3, .. })
    ));

    let replacement = fx.seed(&path, 3, Some(b"A"), b"D");
    let mut redo = first_audit.clone();
    redo["seq"] = json!(4);
    redo["kind"] = json!("redo");
    redo["before_sha"] = json!(original.before_sha);
    redo["after_sha"] = json!(original.after_sha);
    fx.write_values(&[json!(original), first_audit, json!(replacement), redo]);
    assert!(matches!(
        fx.manager().file_events(),
        Err(CheckpointError::CorruptJson { line: 4, .. })
    ));
}

#[test]
fn file_cas_audit_rejects_an_out_of_order_transition_on_the_same_path() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let ab = fx.seed(&path, 1, Some(b"A"), b"B");
    let bc = fx.seed(&path, 2, Some(b"B"), b"C");
    fx.write_rows(&[ab.clone(), bc.clone()]);
    fs::write(&path, b"A").unwrap();

    // A valid-looking forced undo targeting A → B would skip the newer B → C.
    let mut wrong_undo = undo_intent(&ab, b"C", mode(&path));
    wrong_undo["audit_event"]["seq"] = json!(3);
    assert_recovery_refused(&fx, &path, &wrong_undo.to_string());
    fs::remove_file(fx.pending()).unwrap();
    fx.write_values(&[json!(ab), json!(bc), wrong_undo["audit_event"].clone()]);
    assert!(matches!(
        fx.manager().file_events(),
        Err(CheckpointError::CorruptJson { line: 3, .. })
    ));

    let bc_undo = undo_intent(&bc, b"C", mode(&path))["audit_event"].clone();
    let mut ab_undo = undo_intent(&ab, b"B", mode(&path))["audit_event"].clone();
    ab_undo["seq"] = json!(4);
    fx.write_values(&[json!(ab), json!(bc), bc_undo, ab_undo]);

    // A forced redo of B → C would skip A → B, the oldest redoable event.
    let mut wrong_redo = undo_intent(&bc, b"A", mode(&path));
    wrong_redo["audit_event"]["seq"] = json!(5);
    wrong_redo["audit_event"]["kind"] = json!("redo");
    wrong_redo["audit_event"]["after_sha"] = json!(bc.after_sha);
    wrong_redo["after_state"]["sha256"] = json!(bc.after_sha);
    fs::write(&path, b"C").unwrap();
    assert_recovery_refused(&fx, &path, &wrong_redo.to_string());
}

#[derive(Default)]
struct RecordingWarnSink {
    warnings: Mutex<Vec<String>>,
}

impl CheckpointSink for RecordingWarnSink {
    fn warn(&self, msg: &str) {
        self.warnings.lock().unwrap().push(msg.to_owned());
    }
}

fn count_files(dir: &Path) -> usize {
    let mut total = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let meta = entry.metadata().unwrap();
        if meta.is_dir() {
            total += count_files(&entry.path());
        } else if meta.is_file() {
            total += 1;
        }
    }
    total
}

#[test]
fn file_cas_live_create_undo_deletes_and_redo_recreates() {
    let fx = FileFixture::new();
    let path = fx.project.join("created.txt");
    let m = fx.manager();

    let mut create = m
        .snapshot_file(&path, "write", "create-1")
        .unwrap()
        .unwrap();
    m.write_snapshot_atomic(&mut create, b"created payload")
        .unwrap();
    m.finalise_snapshot(create, b"created payload").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"created payload");

    let undone = m.undo(undo_opts(&path));
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert_eq!(undone.completed.len(), 1);
    assert!(!path.exists());

    let redone = m.redo(redo_opts(&path));
    assert!(redone.error.is_none(), "{:?}", redone.error);
    assert_eq!(redone.completed.len(), 1);
    assert_eq!(fs::read(&path).unwrap(), b"created payload");

    let undone_again = m.undo(undo_opts(&path));
    assert!(undone_again.error.is_none(), "{:?}", undone_again.error);
    assert!(!path.exists());

    let kinds = m
        .file_events()
        .unwrap()
        .into_iter()
        .map(|row| row.kind)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            FileEventKind::Create,
            FileEventKind::Undo,
            FileEventKind::Redo,
            FileEventKind::Undo,
        ]
    );
}

#[test]
fn file_cas_on_session_end_conflict_warns_and_preserves_state() {
    let fx = FileFixture::new();
    let path = fx.project.join("note");
    let original = fx.seed(&path, 1, Some(b"A"), b"B");
    fx.write_rows(std::slice::from_ref(&original));
    fs::write(&path, b"outside").unwrap();
    let intent = undo_intent(&original, b"B", mode(&path)).to_string();
    fs::write(fx.pending(), &intent).unwrap();

    let index_before = fs::read(fx.index()).unwrap();
    let blob_a = fx.blob(b"A");
    let blob_b = fx.blob(b"B");
    let blob_a_before = fs::read(&blob_a).unwrap();
    let blob_b_before = fs::read(&blob_b).unwrap();

    let sink = Arc::new(RecordingWarnSink::default());
    let mut cfg = fx.config();
    cfg.keep_on_exit = false;
    cfg.sink = Some(sink.clone());
    CheckpointManager::new(cfg).on_session_end();

    let warnings = sink.warnings.lock().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0].contains("checkpoint session cleanup:"),
        "unexpected warning: {}",
        warnings[0]
    );
    assert_eq!(fs::read_to_string(fx.pending()).unwrap(), intent);
    assert_eq!(fs::read(fx.index()).unwrap(), index_before);
    assert_eq!(fs::read(blob_a).unwrap(), blob_a_before);
    assert_eq!(fs::read(blob_b).unwrap(), blob_b_before);
}

#[test]
fn file_cas_blob_dedup_stores_single_blob() {
    let fx = FileFixture::new();
    let m = fx.manager();
    let content = b"shared-dedup-content";
    let first = fx.project.join("first.txt");
    let second = fx.project.join("second.txt");

    let mut snap1 = m.snapshot_file(&first, "write", "c1").unwrap().unwrap();
    m.write_snapshot_atomic(&mut snap1, content).unwrap();
    m.finalise_snapshot(snap1, content).unwrap();

    let mut snap2 = m.snapshot_file(&second, "write", "c2").unwrap().unwrap();
    m.write_snapshot_atomic(&mut snap2, content).unwrap();
    m.finalise_snapshot(snap2, content).unwrap();

    let mut snap3 = m.snapshot_file(&first, "edit", "c3").unwrap().unwrap();
    m.write_snapshot_atomic(&mut snap3, content).unwrap();
    m.finalise_snapshot(snap3, content).unwrap();

    let blobs_root = fx.dir().join("blobs/sha256");
    let sha = digest(content);
    let expected = blobs_root.join(&sha[..2]).join(&sha[2..4]).join(&sha[4..]);
    assert_eq!(fs::read(&expected).unwrap(), content);
    assert_eq!(count_files(&blobs_root), 1);
}

#[test]
fn file_cas_illegal_indexed_target_rejects_undo_redo_and_file_events() {
    let fx = FileFixture::new();
    let valid = fx.project.join("valid.txt");
    fs::write(&valid, b"B").unwrap();
    let illegal_targets = [
        fx.base.join("outside"),
        fx.project.join(".arbitrate/secret"),
        fx.project.join("nested/.arbitrate/secret"),
    ];
    let m = fx.manager();

    for illegal in illegal_targets {
        let row = fx.seed(&illegal, 1, Some(b"A"), b"B");
        fx.write_rows(&[row]);

        assert!(
            matches!(m.file_events(), Err(CheckpointError::InvalidTarget(_))),
            "file_events should reject {}",
            illegal.display()
        );
        for force in [false, true] {
            assert!(matches!(
                m.undo(UndoOptions {
                    force,
                    ..UndoOptions::default()
                })
                .error,
                Some(CheckpointError::InvalidTarget(_))
            ));
            assert!(matches!(
                m.undo(UndoOptions {
                    force,
                    ..undo_opts(&valid)
                })
                .error,
                Some(CheckpointError::InvalidTarget(_))
            ));
            assert!(matches!(
                m.redo(RedoOptions {
                    force,
                    ..RedoOptions::default()
                })
                .error,
                Some(CheckpointError::InvalidTarget(_))
            ));
            assert!(matches!(
                m.redo(RedoOptions {
                    force,
                    ..redo_opts(&valid)
                })
                .error,
                Some(CheckpointError::InvalidTarget(_))
            ));
        }
    }
}

#[test]
fn file_cas_restore_pending_serializes_explicit_nulls_for_absent_side() {
    let fx = FileFixture::new();
    let path = fx.project.join("created.txt");
    let m = fx.manager();
    let mut create = m
        .snapshot_file(&path, "write", "create-1")
        .unwrap()
        .unwrap();
    m.write_snapshot_atomic(&mut create, b"hello").unwrap();
    m.finalise_snapshot(create, b"hello").unwrap();

    let index = fx.index();
    let backup = index.with_extension("backup");
    let obstruct_on_clock = || {
        let (index, backup) = (index.clone(), backup.clone());
        let armed = AtomicBool::new(false);
        Arc::new(move || {
            if !armed.swap(true, Ordering::SeqCst) {
                fs::rename(&index, &backup).unwrap();
                fs::create_dir(&index).unwrap();
            }
            11
        })
    };

    let mut cfg = fx.config();
    cfg.clock = Some(obstruct_on_clock());
    let undo_fail = CheckpointManager::new(cfg).undo(undo_opts(&path));
    assert!(matches!(undo_fail.error, Some(CheckpointError::Io(_))));
    let undo_pending: Value = serde_json::from_slice(&fs::read(fx.pending()).unwrap()).unwrap();
    let after_obj = undo_pending["after_state"].as_object().unwrap();
    assert_eq!(after_obj.get("exists"), Some(&json!(false)));
    assert_eq!(after_obj.get("sha256"), Some(&Value::Null));
    assert_eq!(after_obj.get("mode"), Some(&Value::Null));

    fs::remove_dir(&index).unwrap();
    fs::rename(&backup, &index).unwrap();
    // Recover the interrupted undo by running a no-op undo (returns NoUndoable after recovery).
    assert!(matches!(
        fx.manager().undo(undo_opts(&path)).error,
        Some(CheckpointError::NoUndoable(_))
    ));
    assert!(!path.exists());

    let mut cfg = fx.config();
    cfg.clock = Some(obstruct_on_clock());
    let redo_fail = CheckpointManager::new(cfg).redo(redo_opts(&path));
    assert!(matches!(redo_fail.error, Some(CheckpointError::Io(_))));
    let redo_pending: Value = serde_json::from_slice(&fs::read(fx.pending()).unwrap()).unwrap();
    let before_obj = redo_pending["before_state"].as_object().unwrap();
    assert_eq!(before_obj.get("exists"), Some(&json!(false)));
    assert_eq!(before_obj.get("sha256"), Some(&Value::Null));
    assert_eq!(before_obj.get("mode"), Some(&Value::Null));
}

#[test]
fn file_cas_multistep_undo_preserves_completed_before_external_modification_and_redo_rejects() {
    let fx = FileFixture::new();
    let file1 = fx.project.join("one.txt");
    let file2 = fx.project.join("two.txt");
    let m = fx.manager();
    fx.write_rows(&[
        fx.seed(&file1, 1, Some(b"A"), b"B"),
        fx.seed(&file2, 2, Some(b"X"), b"Y"),
    ]);
    fs::write(&file1, b"outside").unwrap();
    fs::write(&file2, b"Y").unwrap();

    let outcome = m.undo(UndoOptions {
        path: None,
        count: 2,
        force: false,
    });
    assert_eq!(outcome.completed.len(), 1);
    assert_eq!(outcome.completed[0].event.seq, 2);
    assert_eq!(outcome.completed[0].path, file2);
    assert!(matches!(
        outcome.error,
        Some(CheckpointError::ExternalModification { ref path, op: "undo" }) if path == &file1
    ));
    assert_eq!(fs::read(&file2).unwrap(), b"X");
    assert_eq!(fs::read(&file1).unwrap(), b"outside");

    let redo_err = m.redo(redo_opts(&file2));
    assert!(redo_err.error.is_none(), "{:?}", redo_err.error);
    assert!(m.undo(undo_opts(&file2)).error.is_none());
    fs::write(&file2, b"tampered-before-redo").unwrap();
    let redo_outcome = m.redo(redo_opts(&file2));
    assert!(redo_outcome.completed.is_empty());
    assert!(matches!(
        redo_outcome.error,
        Some(CheckpointError::ExternalModification { ref path, op: "redo" }) if path == &file2
    ));
}
