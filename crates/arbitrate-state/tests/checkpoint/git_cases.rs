use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use arbitrate_core::paths::normalize_canonical_path;
use arbitrate_state::checkpoint::{
    ActionSummary, ChangeKind, CheckpointConfig, CheckpointError, CheckpointEvent,
    CheckpointEventKind, CheckpointManager, CheckpointSink, GitCheckpoint, GitOutput, GitRunner,
    RestoreOptions, SystemGitRunner,
};
use serde_json::{Value, json};

const SESSION: &str = "20261204-090000-0123456789abcdef";
const REF1: &str = "refs/arbitrate/checkpoints/20261204-090000-0123456789abcdef/1";
const SHA1: &str = "0123456789abcdef0123456789abcdef01234567";
const SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_OID: &str = "fedcba9876543210fedcba9876543210fedcba98";

#[derive(Default)]
struct RecordingSink {
    warnings: Mutex<Vec<String>>,
    events: Mutex<Vec<CheckpointEvent>>,
}

impl CheckpointSink for RecordingSink {
    fn warn(&self, msg: &str) {
        self.warnings.lock().unwrap().push(msg.into());
    }

    fn on_checkpoint(&self, event: &CheckpointEvent) {
        self.events.lock().unwrap().push(event.clone());
    }
}

#[derive(Debug, Default)]
struct FakeState {
    calls: Vec<Vec<String>>,
    refs: BTreeMap<String, String>,
    index_obstruction: Option<PathBuf>,
    stash: Option<String>,
    not_repo: bool,
    fail_delete: bool,
    mutate_ref_on_failed_delete: Option<String>,
    fail_ref: bool,
    fail_diff: bool,
    status: Option<io::Result<GitOutput>>,
}

#[derive(Default)]
struct FakeGit(Mutex<FakeState>);

impl GitRunner for FakeGit {
    fn run(&self, _cwd: &Path, args: &[&str]) -> io::Result<GitOutput> {
        let mut state = self.0.lock().unwrap();
        state
            .calls
            .push(args.iter().map(|arg| (*arg).into()).collect());
        let args = args
            .strip_prefix(&["--no-optional-locks"][..])
            .unwrap_or(args);
        let mut out = GitOutput {
            status: 0,
            stdout: String::new(),
            stderr: String::new(),
        };
        match args {
            ["rev-parse", "--is-inside-work-tree"] if state.not_repo => {
                out.status = 128;
                out.stderr = "not a git repository".into();
            }
            ["rev-parse", "--is-inside-work-tree"] => out.stdout = "true\n".into(),
            ["rev-parse", "HEAD"] => out.stdout = format!("{SHA1}\n"),
            ["symbolic-ref", "--quiet", "--short", "HEAD"] => out.stdout = "main\n".into(),
            ["stash", "create", _] => {
                if let Some(sha) = &state.stash {
                    out.stdout = format!("{sha}\n");
                }
            }
            ["update-ref", "--no-deref", "-d", name, previous] => {
                if state.fail_delete || state.refs.get(*name).map(String::as_str) != Some(previous)
                {
                    if let Some(new_oid) = state.mutate_ref_on_failed_delete.take() {
                        state.refs.insert((*name).into(), new_oid);
                    }
                    out.status = 1;
                    out.stderr = "conditional ref deletion failed".into();
                } else {
                    state.refs.remove(*name);
                }
            }
            ["update-ref", "--no-deref", name, new, previous] => {
                if state.refs.contains_key(*name) || *previous != "0".repeat(new.len()) {
                    out.status = 1;
                    out.stderr = "conditional ref creation failed".into();
                } else {
                    state.refs.insert((*name).into(), (*new).into());
                    if let Some(path) = state.index_obstruction.take() {
                        fs::create_dir(&path).unwrap();
                    }
                }
            }
            [
                "for-each-ref",
                "--format=%(objectname)%09%(refname)%09%(symref)",
                "--",
                _,
            ] if state.fail_ref => {
                out.status = 128;
                out.stderr = "cannot read refs".into();
            }
            [
                "for-each-ref",
                "--format=%(objectname)%09%(refname)%09%(symref)",
                "--",
                name,
            ] => {
                if let Some(oid) = state.refs.get(*name) {
                    out.stdout = format!("{oid}\t{name}\t\n");
                }
            }
            ["symbolic-ref", "--quiet", _] => out.status = 1,
            ["diff", "--name-only", _] if state.fail_diff => out.status = 128,
            ["diff", "--name-only", _] => out.stdout = "a.txt\nb.txt\n".into(),
            ["status", "--porcelain"] => {
                if let Some(status) = state.status.take() {
                    return status;
                }
            }
            ["read-tree", "--reset", "-u", _] => {}
            _ => panic!("unexpected Git invocation: {args:?}"),
        }
        Ok(out)
    }
}

static TEMP_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct GitFixture {
    base: PathBuf,
    project: PathBuf,
    git: Arc<FakeGit>,
    sink: Arc<RecordingSink>,
}

impl GitFixture {
    fn new() -> Self {
        let base = loop {
            let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "arbitrate-checkpoint-git-{}-{seq}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("failed to create {}: {err}", path.display()),
            }
        };
        let project = base.join("workspace");
        fs::create_dir(&project).unwrap();
        let fixture = Self {
            base,
            project: normalize_canonical_path(&project.canonicalize().unwrap()),
            git: Arc::default(),
            sink: Arc::default(),
        };
        fixture.git.0.lock().unwrap().stash = Some(SHA1.into());
        fixture
    }

    fn config(&self) -> CheckpointConfig {
        CheckpointConfig {
            root: self.base.join("state"),
            session_id: SESSION.into(),
            project_abs: self.project.clone(),
            cwd: self.project.clone(),
            keep_on_exit: false,
            sink: Some(self.sink.clone()),
            git: Some(self.git.clone()),
            clock: Some(Arc::new(|| 42)),
        }
    }

    fn manager(&self) -> CheckpointManager {
        CheckpointManager::new(self.config())
    }

    fn write_index(&self, rows: &[GitCheckpoint]) -> PathBuf {
        let dir = self.manager().checkpoint_dir().unwrap();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("checkpoints.jsonl");
        fs::write(
            &path,
            rows.iter()
                .map(|row| format!("{}\n", serde_json::to_string(row).unwrap()))
                .collect::<String>(),
        )
        .unwrap();
        path
    }
}

impl Drop for GitFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn action(label: &str) -> ActionSummary {
    ActionSummary {
        kind: ChangeKind::Edit,
        label: label.into(),
    }
}

fn record(turn: u64, oid: &str) -> GitCheckpoint {
    GitCheckpoint {
        schema_version: 1,
        turn,
        ref_name: format!("refs/arbitrate/checkpoints/{SESSION}/{turn}"),
        commit_sha: oid.into(),
        kind: ChangeKind::Edit,
        label: "edit a.txt".into(),
        created_at: 42,
        head_before: String::new(),
        branch: String::new(),
    }
}

fn intent(op: &str, record: &GitCheckpoint, old_oid: Option<&str>, new_oid: Option<&str>) -> Value {
    json!({
        "schema_version": 1,
        "op": op,
        "ref_name": record.ref_name,
        "old_oid": old_oid,
        "new_oid": new_oid,
        "record": record,
    })
}

#[test]
fn git_checkpoints_are_once_per_turn_with_unicode_labels_and_fresh_numbers() {
    let fixture = GitFixture::new();
    let first = fixture.manager();
    let stale = fixture.manager();
    assert!(!fixture.config().root.exists());
    let long = "界".repeat(61);
    first.maybe_create_git(&action(&long));
    first.maybe_create_git(&action("same turn"));
    stale.maybe_create_git(&action("second manager"));
    first.on_pre_turn();
    first.maybe_create_git(&action("fresh turn"));

    let rows = first.list_git_checkpoints().unwrap();
    assert_eq!(
        rows.iter().map(|row| row.turn).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(rows[0].label, format!("{}…", "界".repeat(59)));
    assert_eq!(rows[0].head_before, SHA1);
    assert_eq!(rows[0].branch, "main");
    assert_eq!(rows[0].created_at, 42);
    let events = fixture.sink.events.lock().unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(
        events[0],
        CheckpointEvent {
            kind: CheckpointEventKind::Git,
            turn: 1,
            path: None,
            seq: 0,
            label: rows[0].label.clone(),
        }
    );
}

#[test]
fn git_clean_worktree_keeps_the_turn_armed() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    fixture.git.0.lock().unwrap().stash = None;
    manager.maybe_create_git(&action("clean"));
    assert!(manager.list_git_checkpoints().unwrap().is_empty());
    assert!(fixture.sink.events.lock().unwrap().is_empty());
    assert!(fixture.git.0.lock().unwrap().refs.is_empty());
    fixture.git.0.lock().unwrap().stash = Some(SHA1.into());
    manager.maybe_create_git(&action("dirty later this turn"));
    assert_eq!(manager.list_git_checkpoints().unwrap()[0].turn, 1);
}

#[test]
fn gated_git_capture_skips_runner_and_preserves_the_turn() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    manager.maybe_create_git_gated(&action("revoked"), || false);
    let script = fixture.git.0.lock().unwrap();
    assert!(script.calls.is_empty());
    assert!(script.refs.is_empty());
    drop(script);
    manager.maybe_create_git_gated(&action("current"), || true);
    let rows = manager.list_git_checkpoints().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "current");
}

#[test]
fn git_non_repository_warns_once_and_invalid_session_never_invokes_git() {
    let fixture = GitFixture::new();
    fixture.git.0.lock().unwrap().not_repo = true;
    let manager = fixture.manager();
    manager.maybe_create_git(&action("first"));
    manager.on_pre_turn();
    manager.maybe_create_git(&action("second"));
    assert_eq!(fixture.sink.warnings.lock().unwrap().len(), 1);
    assert_eq!(fixture.git.0.lock().unwrap().calls.len(), 1);

    let mut cfg = fixture.config();
    cfg.session_id = "../elsewhere".into();
    let invalid = CheckpointManager::new(cfg);
    invalid.maybe_create_git(&action("invalid"));
    assert!(matches!(
        invalid.list_git_checkpoints(),
        Err(CheckpointError::InvalidSessionId(_))
    ));
    assert!(matches!(
        invalid.restore_git(RestoreOptions::default()),
        Err(CheckpointError::InvalidSessionId(_))
    ));
    assert!(matches!(
        invalid.prune_git(42),
        Err(CheckpointError::InvalidSessionId(_))
    ));
    assert_eq!(fixture.git.0.lock().unwrap().calls.len(), 1);
}

#[test]
fn git_mutations_use_full_oid_compare_and_swap() {
    for oid in [SHA1, SHA256] {
        let fixture = GitFixture::new();
        fixture.git.0.lock().unwrap().stash = Some(oid.into());
        let manager = fixture.manager();
        manager.maybe_create_git(&action("snapshot"));
        assert_eq!(manager.prune_git(42).unwrap(), 0);
        assert_eq!(manager.prune_git(43).unwrap(), 1);
        let state = fixture.git.0.lock().unwrap();
        assert!(state.refs.is_empty());
        let commands = state
            .calls
            .iter()
            .filter(|call| call[0] == "update-ref")
            .collect::<Vec<_>>();
        assert_eq!(
            commands,
            [
                &vec![
                    "update-ref",
                    "--no-deref",
                    REF1,
                    oid,
                    &"0".repeat(oid.len())
                ],
                &vec!["update-ref", "--no-deref", "-d", REF1, oid]
            ]
        );
        drop(state);
        assert!(manager.list_git_checkpoints().unwrap().is_empty());
        manager.on_pre_turn();
        manager.maybe_create_git(&action("after pruning"));
        assert_eq!(manager.list_git_checkpoints().unwrap()[0].turn, 2);
    }
}

#[test]
fn git_recovers_ref_after_index_publish_failure_without_capturing_same_turn_twice() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    let index = manager.checkpoint_dir().unwrap().join("checkpoints.jsonl");
    fixture.git.0.lock().unwrap().index_obstruction = Some(index.clone());
    manager.maybe_create_git(&action("original"));
    assert!(matches!(
        manager.list_git_checkpoints(),
        Err(CheckpointError::RecoveryRequired(_))
    ));
    assert!(fixture.sink.events.lock().unwrap().is_empty());
    assert_eq!(fixture.git.0.lock().unwrap().refs.get(REF1).unwrap(), SHA1);
    fs::remove_dir(index).unwrap();
    manager.maybe_create_git(&action("same turn retry"));
    let rows = manager.list_git_checkpoints().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "original");
    assert_eq!(fixture.sink.events.lock().unwrap().len(), 1);

    fixture.manager().maybe_create_git(&action("reopened"));
    assert_eq!(manager.list_git_checkpoints().unwrap()[1].turn, 2);
}

#[test]
fn git_offline_list_accepts_complete_oids_and_rejects_corrupt_rows() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    let mut first = record(1, SHA1);
    first.head_before = SHA1.into();
    let second = record(2, SHA256);
    let path = fixture.write_index(&[first.clone(), second.clone()]);
    assert_eq!(
        manager.list_git_checkpoints().unwrap(),
        [first.clone(), second]
    );
    for bad_oid in [
        "abc123",
        &SHA1.to_uppercase(),
        &"x".repeat(64),
        &"0".repeat(40),
    ] {
        let mut row = first.clone();
        row.commit_sha = bad_oid.into();
        fixture.write_index(&[row]);
        assert!(matches!(
            manager.list_git_checkpoints(),
            Err(CheckpointError::CorruptJson { line: 1, .. })
        ));
    }
    let mut row = first.clone();
    row.ref_name.push('0');
    fixture.write_index(&[row]);
    assert!(matches!(
        manager.list_git_checkpoints(),
        Err(CheckpointError::CorruptJson { line: 1, .. })
    ));

    let serialized = serde_json::to_string(&first).unwrap();
    fs::write(&path, serialized.replace("\"schema_version\":1,", "")).unwrap();
    assert!(matches!(
        manager.list_git_checkpoints(),
        Err(CheckpointError::MissingSchemaVersion { line: 1, .. })
    ));
    fs::write(
        &path,
        serialized.replace("\"schema_version\":1", "\"schema_version\":2"),
    )
    .unwrap();
    assert!(matches!(
        manager.list_git_checkpoints(),
        Err(CheckpointError::InvalidSchemaVersion {
            line: 1,
            found: 2,
            ..
        })
    ));
    fs::write(&path, format!("[{serialized}]")).unwrap();
    assert!(matches!(
        manager.list_git_checkpoints(),
        Err(CheckpointError::CorruptJson { line: 1, .. })
    ));
    fs::write(&path, " ".repeat(4 * 1024 * 1024 + 1)).unwrap();
    assert!(matches!(
        manager.list_git_checkpoints(),
        Err(CheckpointError::LineTooLong { line: 1, .. })
    ));
    assert!(fixture.git.0.lock().unwrap().calls.is_empty());

    let bytes = fs::read(&path).unwrap();
    manager.maybe_create_git(&action("must keep corrupt index"));
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert!(fixture.git.0.lock().unwrap().refs.is_empty());
}

#[test]
fn git_restore_requires_an_owned_ref_and_fails_closed_when_status_fails() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    assert!(matches!(
        manager.restore_git(RestoreOptions::default()),
        Err(CheckpointError::NoGitCheckpoints)
    ));
    manager.maybe_create_git(&action("snapshot"));
    assert!(matches!(
        manager.restore_git(RestoreOptions {
            turn: 99,
            ..RestoreOptions::default()
        }),
        Err(CheckpointError::TurnNotFound(99))
    ));
    {
        let mut state = fixture.git.0.lock().unwrap();
        state.refs.insert(REF1.into(), OTHER_OID.into());
        state.calls.clear();
    }
    assert!(matches!(
        manager.restore_git(RestoreOptions::default()),
        Err(CheckpointError::GitCommand(_))
    ));
    assert!(manager.prune_git(43).is_err());
    assert_eq!(manager.list_git_checkpoints().unwrap().len(), 1);

    {
        let mut state = fixture.git.0.lock().unwrap();
        assert_eq!(state.refs.get(REF1).unwrap(), OTHER_OID);
        state.refs.insert(REF1.into(), SHA1.into());
    }
    for fault in [
        Ok(GitOutput {
            status: 128,
            stdout: String::new(),
            stderr: "status failed".into(),
        }),
        Err(io::Error::other("spawn failure")),
    ] {
        fixture.git.0.lock().unwrap().status = Some(fault);
        assert!(matches!(
            manager.restore_git(RestoreOptions::default()),
            Err(CheckpointError::GitCommand(_))
        ));
    }
    fixture.git.0.lock().unwrap().status = Some(Ok(GitOutput {
        status: 0,
        stdout: " M a.txt\n".into(),
        stderr: String::new(),
    }));
    assert!(matches!(
        manager.restore_git(RestoreOptions::default()),
        Err(CheckpointError::DirtyWorkingTree(_))
    ));
    let result = manager
        .restore_git(RestoreOptions {
            force: true,
            dry_run: true,
            turn: 0,
        })
        .unwrap();
    assert!(result.dry_run);
    assert_eq!(result.affected_files, ["a.txt", "b.txt"]);
    assert_eq!(result.checkpoint.turn, 1);
    assert!(
        !fixture
            .git
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|call| call[0] == "read-tree")
    );
    fixture.git.0.lock().unwrap().fail_diff = true;
    let result = manager
        .restore_git(RestoreOptions {
            force: true,
            ..RestoreOptions::default()
        })
        .unwrap();
    assert!(result.affected_files.is_empty());
    assert_eq!(
        fixture.git.0.lock().unwrap().calls.last().unwrap(),
        &["read-tree", "--reset", "-u", SHA1]
    );
}

#[test]
fn git_prune_preserves_the_record_when_deletion_fails_and_can_retry() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    manager.maybe_create_git(&action("snapshot"));
    fixture.git.0.lock().unwrap().fail_delete = true;
    assert_eq!(manager.prune_git(43).unwrap(), 0);
    assert_eq!(manager.list_git_checkpoints().unwrap().len(), 1);
    assert_eq!(fixture.sink.warnings.lock().unwrap().len(), 1);
    fixture.git.0.lock().unwrap().fail_delete = false;
    assert_eq!(manager.prune_git(43).unwrap(), 1);
    assert!(manager.list_git_checkpoints().unwrap().is_empty());
}

#[test]
fn git_dry_run_leaves_pending_recovery_and_missing_state_untouched() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    let opts = RestoreOptions {
        dry_run: true,
        force: true,
        ..RestoreOptions::default()
    };
    assert!(matches!(
        manager.restore_git(opts.clone()),
        Err(CheckpointError::NoGitCheckpoints)
    ));
    assert!(!fixture.config().root.exists());

    let row = record(1, SHA1);
    let index = fixture.write_index(&[]);
    let pending = index.with_file_name("git-checkpoint-pending.json");
    let bytes = intent("create", &row, None, Some(SHA1)).to_string();
    fs::write(&pending, &bytes).unwrap();
    fixture
        .git
        .0
        .lock()
        .unwrap()
        .refs
        .insert(REF1.into(), SHA1.into());
    assert!(matches!(
        manager.restore_git(opts),
        Err(CheckpointError::RecoveryRequired(path)) if path == pending
    ));
    assert_eq!(fs::read(pending).unwrap(), bytes.as_bytes());
    assert_eq!(fs::read(index).unwrap(), b"");
}

#[test]
fn git_intents_require_explicit_nulls_and_exact_object_shape() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    let row = record(1, SHA1);
    let path = fixture.write_index(&[]);
    let pending = path.with_file_name("git-checkpoint-pending.json");
    let index_bytes = fs::read(&path).unwrap();
    fixture
        .git
        .0
        .lock()
        .unwrap()
        .refs
        .insert(REF1.into(), SHA1.into());
    let valid = intent("create", &row, None, Some(SHA1));
    let mut malformed = Vec::new();
    for field in ["old_oid", "new_oid"] {
        let mut value = valid.clone();
        value.as_object_mut().unwrap().remove(field);
        malformed.push(value.to_string());
    }
    for (field, replacement) in [
        ("schema_version", json!(2)),
        ("old_oid", json!(SHA1)),
        ("new_oid", json!(OTHER_OID)),
        ("ref_name", json!("refs/heads/main")),
        ("extra", json!(true)),
        ("record", json!([1, 1, REF1, SHA1, "edit", "", 42, "", ""])),
    ] {
        let mut value = valid.clone();
        value[field] = replacement;
        malformed.push(value.to_string());
    }
    malformed.push(valid.to_string().replacen('{', "{\"old_oid\":null,", 1));
    malformed.push(
        valid
            .to_string()
            .replace("\"record\":{", "\"record\":{\"turn\":1,"),
    );
    malformed.push(format!(
        "[1,\"create\",\"{REF1}\",null,\"{SHA1}\",{}]",
        valid["record"]
    ));

    for bad in malformed {
        fs::write(&pending, &bad).unwrap();
        assert!(
            matches!(manager.prune_git(42), Err(CheckpointError::RecoveryRequired(p)) if p == pending),
            "{bad}"
        );
        assert_eq!(fs::read(&pending).unwrap(), bad.as_bytes());
        assert_eq!(fs::read(&path).unwrap(), index_bytes);
    }
    assert!(fixture.git.0.lock().unwrap().calls.is_empty());
    let mut future_record = valid;
    future_record["record"]["extra"] = json!(true);
    fs::write(&pending, future_record.to_string()).unwrap();
    assert!(matches!(
        manager.list_git_checkpoints(),
        Err(CheckpointError::RecoveryRequired(_))
    ));
    assert!(fixture.git.0.lock().unwrap().calls.is_empty());
    assert_eq!(manager.prune_git(42).unwrap(), 0);
    assert_eq!(
        manager.list_git_checkpoints().unwrap(),
        std::slice::from_ref(&row)
    );
    assert!(!pending.exists());

    fixture.git.0.lock().unwrap().refs.clear();
    fs::write(
        &pending,
        intent("prune", &row, Some(SHA1), None).to_string(),
    )
    .unwrap();
    assert_eq!(manager.prune_git(42).unwrap(), 0);
    assert!(manager.list_git_checkpoints().unwrap().is_empty());
    assert!(!pending.exists());
}

#[test]
fn git_intent_recovery_distinguishes_absence_from_ref_lookup_failure() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    let row = record(1, SHA1);
    let path = fixture.write_index(&[]);
    let pending = path.with_file_name("git-checkpoint-pending.json");
    let raw = intent("create", &row, None, Some(SHA1)).to_string();
    fs::write(&pending, &raw).unwrap();
    fixture.git.0.lock().unwrap().fail_ref = true;
    assert!(matches!(
        manager.prune_git(42),
        Err(CheckpointError::GitCommand(_))
    ));
    assert_eq!(fs::read(&pending).unwrap(), raw.as_bytes());
    fixture.git.0.lock().unwrap().fail_ref = false;
    assert_eq!(manager.prune_git(42).unwrap(), 0);
    assert!(!pending.exists());
    assert!(manager.list_git_checkpoints().unwrap().is_empty());
}

#[test]
fn git_reports_conflicting_intent_states_without_altering_refs_or_records() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    let row = record(1, SHA1);
    let mut different_row = row.clone();
    different_row.label = "different published row".into();
    let cases = [
        (
            intent("create", &row, None, Some(SHA1)),
            vec![different_row],
            Some(SHA1),
        ),
        (
            intent("create", &row, None, Some(SHA1)),
            vec![row.clone()],
            None,
        ),
        (
            intent("create", &row, None, Some(SHA1)),
            vec![],
            Some(OTHER_OID),
        ),
        (intent("prune", &row, Some(SHA1), None), vec![], Some(SHA1)),
    ];
    for (intent, before, oid) in cases {
        let index = fixture.write_index(&before);
        let bytes = fs::read(&index).unwrap();
        let pending = index.with_file_name("git-checkpoint-pending.json");
        let intent = intent.to_string();
        fs::write(&pending, &intent).unwrap();
        {
            let mut state = fixture.git.0.lock().unwrap();
            state.refs.clear();
            if let Some(oid) = oid {
                state.refs.insert(REF1.into(), oid.into());
            }
            state.calls.clear();
        }
        assert!(matches!(
            manager.prune_git(42),
            Err(CheckpointError::RecoveryRequired(path)) if path == pending
        ));
        assert_eq!(fs::read(&pending).unwrap(), intent.as_bytes());
        assert_eq!(fs::read(&index).unwrap(), bytes);
        let state = fixture.git.0.lock().unwrap();
        assert_eq!(state.refs.get(REF1).map(String::as_str), oid);
        assert!(!state.calls.iter().any(|call| call[0] == "update-ref"));
    }
}

#[test]
fn git_warn_and_event_callbacks_can_query_checkpoint_history() {
    #[derive(Default)]
    struct QueryingSink {
        manager: Mutex<std::sync::Weak<CheckpointManager>>,
        row_counts: Mutex<Vec<usize>>,
    }

    impl QueryingSink {
        fn query(&self) {
            let manager = self.manager.lock().unwrap().upgrade().unwrap();
            let (sender, receiver) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = sender.send(manager.list_git_checkpoints().map(|rows| rows.len()));
            });
            let count = receiver
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("checkpoint callback attempted to read while writer was locked")
                .unwrap();
            self.row_counts.lock().unwrap().push(count);
        }
    }

    impl CheckpointSink for QueryingSink {
        fn warn(&self, _: &str) {
            self.query();
        }

        fn on_checkpoint(&self, _: &CheckpointEvent) {
            self.query();
        }
    }

    let fixture = GitFixture::new();
    let mut cfg = fixture.config();
    let sink = Arc::new(QueryingSink::default());
    cfg.sink = Some(sink.clone());
    let manager = Arc::new(CheckpointManager::new(cfg));
    *sink.manager.lock().unwrap() = Arc::downgrade(&manager);
    manager.maybe_create_git(&action("snapshot"));
    fixture.git.0.lock().unwrap().fail_delete = true;
    assert_eq!(manager.prune_git(43).unwrap(), 0);
    assert_eq!(*sink.row_counts.lock().unwrap(), [1, 1]);
}

#[test]
fn git_real_restore_preserves_head_and_restores_tracked_content() {
    let fixture = GitFixture::new();
    let git = |args: &[&str]| {
        let out = SystemGitRunner.run(&fixture.project, args).unwrap();
        assert_eq!(out.status, 0, "git {args:?}: {}", out.stderr);
        out.stdout
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "checkpoint test"]);
    git(&["config", "user.email", "checkpoint@example.invalid"]);
    git(&["config", "commit.gpgsign", "false"]);
    git(&["config", "core.autocrlf", "false"]);
    let tracked = fixture.project.join("tracked.txt");
    fs::write(&tracked, "initial\n").unwrap();
    git(&["add", "tracked.txt"]);
    git(&["commit", "-qm", "initial"]);
    let head = git(&["rev-parse", "HEAD"]);

    let mut cfg = fixture.config();
    cfg.git = None;
    let manager = CheckpointManager::new(cfg);
    fs::write(&tracked, "checkpoint\n").unwrap();
    manager.maybe_create_git(&action("track current work"));
    fs::write(&tracked, "later\n").unwrap();
    let restore = manager
        .restore_git(RestoreOptions {
            force: true,
            ..RestoreOptions::default()
        })
        .unwrap();
    assert_eq!(restore.checkpoint.turn, 1);
    assert_eq!(fs::read_to_string(tracked).unwrap(), "checkpoint\n");
    assert_eq!(git(&["rev-parse", "HEAD"]), head);

    let checkpoint_oid = restore.checkpoint.commit_sha;
    let decoy = format!("refs/heads/{REF1}");
    git(&["update-ref", &decoy, &checkpoint_oid]);
    git(&["update-ref", "-d", REF1]);
    assert!(matches!(
        manager.restore_git(RestoreOptions {
            force: true,
            ..RestoreOptions::default()
        }),
        Err(CheckpointError::GitCommand(_))
    ));
    assert!(manager.prune_git(43).is_err());
    assert_eq!(git(&["rev-parse", &decoy]).trim(), checkpoint_oid);

    git(&["symbolic-ref", REF1, &decoy]);
    assert!(manager.prune_git(43).is_err());
    assert_eq!(git(&["rev-parse", &decoy]).trim(), checkpoint_oid);
    git(&["symbolic-ref", "-d", REF1]);
    git(&["update-ref", REF1, &checkpoint_oid]);
    assert_eq!(manager.prune_git(43).unwrap(), 1);
    assert!(manager.list_git_checkpoints().unwrap().is_empty());
}

#[test]
fn git_real_dry_run_preserves_the_index_and_verifies_the_exact_ref() {
    let fixture = GitFixture::new();
    let git = |args: &[&str]| {
        let out = SystemGitRunner.run(&fixture.project, args).unwrap();
        assert_eq!(out.status, 0, "git {args:?}: {}", out.stderr);
        out.stdout
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "checkpoint test"]);
    git(&["config", "user.email", "checkpoint@example.invalid"]);
    git(&["config", "commit.gpgsign", "false"]);
    git(&["config", "core.autocrlf", "false"]);
    let tracked = fixture.project.join("tracked.txt");
    fs::write(&tracked, b"head\n").unwrap();
    git(&["add", "tracked.txt"]);
    git(&["commit", "-qm", "initial"]);
    let mut cfg = fixture.config();
    cfg.git = None;
    let manager = CheckpointManager::new(cfg);
    fs::write(&tracked, b"checkpoint\n").unwrap();
    manager.maybe_create_git(&action("capture"));
    // Change the stat data deterministically while putting the clean HEAD bytes back.
    fs::rename(
        &tracked,
        fixture.project.join(".git/previous-worktree-file"),
    )
    .unwrap();
    fs::write(&tracked, b"head\n").unwrap();
    let index_path = fixture.project.join(".git/index");
    let index = fs::read(&index_path).unwrap();

    let opts = RestoreOptions {
        dry_run: true,
        ..RestoreOptions::default()
    };
    let result = manager.restore_git(opts.clone()).unwrap();
    assert_eq!(result.affected_files, ["tracked.txt"]);
    assert!(
        fs::read(&index_path).unwrap() == index,
        "a dry run refreshed .git/index"
    );
    assert_eq!(fs::read(tracked).unwrap(), b"head\n");

    let decoy = format!("refs/heads/{REF1}");
    git(&["update-ref", &decoy, &result.checkpoint.commit_sha]);
    git(&["update-ref", "-d", REF1]);
    assert!(matches!(
        manager.restore_git(opts),
        Err(CheckpointError::GitCommand(_))
    ));
    assert!(fs::read(&index_path).unwrap() == index);
}

#[test]
fn on_session_end_without_keep_removes_file_checkpoints_but_preserves_git_and_lock() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    assert!(!fixture.config().keep_on_exit);

    manager.maybe_create_git(&action("git checkpoint"));
    let note = fixture.project.join("note.txt");
    let mut snap = manager
        .snapshot_file(&note, "write", "c1")
        .unwrap()
        .unwrap();
    manager.write_snapshot_atomic(&mut snap, b"hello").unwrap();
    manager.finalise_snapshot(snap, b"hello").unwrap();

    let session_dir = manager.checkpoint_dir().unwrap();
    let file_dir = manager.file_checkpoint_dir().unwrap();
    let git_index = session_dir.join("checkpoints.jsonl");
    let lock_path = session_dir
        .ancestors()
        .nth(2)
        .unwrap()
        .join(".checkpoint.lock");

    assert!(file_dir.is_dir());
    assert!(git_index.is_file());
    assert!(lock_path.is_file());
    assert_eq!(
        fixture
            .git
            .0
            .lock()
            .unwrap()
            .refs
            .get(REF1)
            .map(String::as_str),
        Some(SHA1)
    );

    manager.on_session_end();

    assert!(!file_dir.exists());
    assert!(git_index.is_file());
    assert!(lock_path.is_file());
    assert_eq!(manager.list_git_checkpoints().unwrap().len(), 1);
    assert_eq!(
        fixture
            .git
            .0
            .lock()
            .unwrap()
            .refs
            .get(REF1)
            .map(String::as_str),
        Some(SHA1)
    );
}

#[test]
fn git_pending_intents_serialize_explicit_null_oids() {
    let fixture = GitFixture::new();
    let manager = fixture.manager();
    let session_dir = manager.checkpoint_dir().unwrap();
    let index = session_dir.join("checkpoints.jsonl");
    let pending = session_dir.join("git-checkpoint-pending.json");

    fixture.git.0.lock().unwrap().index_obstruction = Some(index.clone());
    manager.maybe_create_git(&action("create intent"));
    let create_raw: Value = serde_json::from_slice(&fs::read(&pending).unwrap()).unwrap();
    let create_obj = create_raw.as_object().unwrap();
    assert_eq!(create_obj.get("op"), Some(&json!("create")));
    assert_eq!(create_obj.get("old_oid"), Some(&Value::Null));
    assert_eq!(create_obj.get("new_oid"), Some(&json!(SHA1)));

    fs::remove_dir(&index).unwrap();
    manager.maybe_create_git(&action("recover create"));
    assert_eq!(manager.list_git_checkpoints().unwrap().len(), 1);
    assert!(!pending.exists());

    {
        let mut state = fixture.git.0.lock().unwrap();
        state.fail_delete = true;
        state.mutate_ref_on_failed_delete = Some(OTHER_OID.into());
    }
    assert!(matches!(
        manager.prune_git(43),
        Err(CheckpointError::RecoveryRequired(ref path)) if path == &pending
    ));
    let prune_raw: Value = serde_json::from_slice(&fs::read(&pending).unwrap()).unwrap();
    let prune_obj = prune_raw.as_object().unwrap();
    assert_eq!(prune_obj.get("op"), Some(&json!("prune")));
    assert_eq!(prune_obj.get("old_oid"), Some(&json!(SHA1)));
    assert_eq!(prune_obj.get("new_oid"), Some(&Value::Null));
}
