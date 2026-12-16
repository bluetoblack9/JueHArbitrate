mod support;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use arbitrate_state::{
    checkpoint::{ActionSummary, ChangeKind, CheckpointConfig, CheckpointManager},
    session::{Session, Store},
};
use support::TempRoot;

fn run(root: &TempRoot, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arbitrate"));
    command
        .current_dir(root.project("caller"))
        .env("SEEK_HOME", root.user_root())
        .env_remove("SEEK_SESSIONS_DIR")
        .args(args);
    command.output().unwrap()
}

fn managed_session(root: &TempRoot, project: &Path) -> (String, CheckpointManager) {
    let session = Session::new("model", project.to_str().unwrap(), "", false, false).unwrap();
    let id = session.id.clone();
    Store::at(root.user_root().join("sessions"))
        .unwrap()
        .create(session)
        .unwrap();
    let manager = CheckpointManager::new(CheckpointConfig {
        root: root.user_root(),
        session_id: id.clone(),
        project_abs: project.to_path_buf(),
        cwd: project.to_path_buf(),
        keep_on_exit: true,
        sink: None,
        git: None,
        clock: Some(std::sync::Arc::new(|| 1_709_251_199)),
    });
    (id, manager)
}

fn stdout(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn checkpoint_help_and_parser_failure_use_the_expected_streams() {
    let root = TempRoot::new("checkpoint-help");
    assert!(stdout(run(&root, &["checkpoint", "help"])).contains("arbitrate checkpoint"));
    let out = run(&root, &["checkpoint", "list", "-h"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("Usage of checkpoint list:"));
    assert!(err.contains("arbitrate: flag: help requested"));

    let out = run(&root, &["checkpoint", "restore", "-1"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("flag provided but not defined: -1")
    );
    let out = run(&root, &["checkpoint", "prune", "--before", "2025-02-29"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("could not parse --before")
    );
}

#[test]
fn file_undo_and_redo_use_saved_cwd_and_report_partial_results() {
    let root = TempRoot::new("checkpoint-files");
    let project = root.project_canonical("workspace");
    let (id, manager) = managed_session(&root, &project);
    let path = project.join("note");
    fs::write(&path, "before").unwrap();
    let snapshot = manager
        .snapshot_file(&path, "edit", "edit")
        .unwrap()
        .unwrap();
    fs::write(&path, "after").unwrap();
    manager.finalise_snapshot(snapshot, b"after").unwrap();

    let output = run(
        &root,
        &["undo", "--session", &id, "-n", "2", path.to_str().unwrap()],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .starts_with("undone: ")
    );
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("no undoable")
    );
    assert_eq!(fs::read(&path).unwrap(), b"before");

    assert!(stdout(run(&root, &["redo", "-n", "-2"])).starts_with("redone: "));
    assert_eq!(fs::read(&path).unwrap(), b"after");
    let output = run(&root, &["redo"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("no redoable")
    );
    assert_eq!(stdout(run(&root, &["checkpoint", "ls", "--json"])), "");
    assert!(manager.file_checkpoint_dir().unwrap().is_dir());
}

fn git(project: &Path, args: &[&str]) -> String {
    stdout(
        Command::new("git")
            .current_dir(project)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .output()
            .unwrap(),
    )
}

#[test]
fn git_checkpoint_list_dry_run_restore_and_prune() {
    let root = TempRoot::new("checkpoint-git");
    let project = root.project_canonical("workspace");
    git(&project, &["init", "-q"]);
    let path = project.join("note");
    fs::write(&path, "initial").unwrap();
    git(&project, &["add", "note"]);
    git(
        &project,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "commit",
            "-qm",
            "initial",
        ],
    );
    let head = git(&project, &["rev-parse", "HEAD"]);
    git(&project, &["config", "user.name", "Test"]);
    git(&project, &["config", "user.email", "test@example.test"]);

    let (id, manager) = managed_session(&root, &project);
    for contents in ["captured", "latest"] {
        fs::write(&path, contents).unwrap();
        manager.on_pre_turn();
        manager.maybe_create_git(&ActionSummary {
            kind: ChangeKind::Write,
            label: contents.into(),
        });
    }
    let output = stdout(run(&root, &["checkpoint", "list", "--session", &id]));
    assert!(output.contains("2024-02-29 23:59:59"));
    assert!(output.find("captured").unwrap() < output.find("latest").unwrap());
    let jsonl = stdout(run(&root, &["checkpoint", "list", "--json"]));
    let turns: Vec<_> = jsonl
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["turn"]
                .as_u64()
                .unwrap()
        })
        .collect();
    assert_eq!(turns, [1, 2]);

    fs::write(&path, "dirty").unwrap();
    assert!(
        stdout(run(
            &root,
            &["checkpoint", "restore", "--force", "--dry-run", "1"]
        ))
        .contains("would restore turn 1")
    );
    assert_eq!(fs::read(&path).unwrap(), b"dirty");
    assert!(
        stdout(run(
            &root,
            &["checkpoint", "restore", "--force", "--", "-1"]
        ))
        .contains("restored turn 2")
    );
    assert_eq!(fs::read(&path).unwrap(), b"latest");
    assert_eq!(git(&project, &["rev-parse", "HEAD"]), head);

    assert!(
        stdout(run(
            &root,
            &[
                "checkpoint",
                "prune",
                "--before",
                "2024-03-01T00:59:59+01:00"
            ]
        ))
        .contains("pruned 0 checkpoint(s)")
    );
    assert!(
        stdout(run(
            &root,
            &["checkpoint", "prune", "--before", "2024-03-01"]
        ))
        .contains("pruned 2 checkpoint(s)")
    );
    assert!(stdout(run(&root, &["checkpoint", "list", "--json"])).is_empty());
}

#[cfg(unix)]
#[test]
fn checkpoint_and_undo_work_from_symlinked_cwd() {
    let root = TempRoot::new("symlink-checkpoint");
    let canonical = root.project_canonical("cwd");
    let link = root.path.join("cwd-link");
    std::os::unix::fs::symlink(&canonical, &link).unwrap();

    let file = canonical.join("notes.txt");
    fs::write(&file, "v1").unwrap();

    // Case A: session recorded with canonical cwd, undo/redo invoked via relative path from symlinked cwd.
    let (id, manager) = managed_session(&root, &canonical);
    let snap = manager
        .snapshot_file(&file, "edit", "edit")
        .unwrap()
        .unwrap();
    fs::write(&file, "v2").unwrap();
    manager.finalise_snapshot(snap, b"v2").unwrap();

    let out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .current_dir(&link)
        .env("SEEK_HOME", root.user_root())
        .env_remove("SEEK_SESSIONS_DIR")
        .args(["undo", "--session", &id, "notes.txt"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "undo failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(&file).unwrap(), b"v1");

    let out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .current_dir(&link)
        .env("SEEK_HOME", root.user_root())
        .env_remove("SEEK_SESSIONS_DIR")
        .args(["redo", "--session", &id, "notes.txt"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "redo failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(&file).unwrap(), b"v2");

    // Case B: session with empty cwd falls back to symlinked current_dir and still resolves canonical project root.
    let store = Store::at(root.user_root().join("sessions")).unwrap();
    let empty_cwd_session = Session::new("deepseek-flash", "", "sys", false, false).unwrap();
    let empty_id = empty_cwd_session.id.clone();
    store.create(empty_cwd_session).unwrap();
    let mgr_b = CheckpointManager::new(CheckpointConfig {
        root: root.user_root(),
        session_id: empty_id.clone(),
        project_abs: canonical.clone(),
        cwd: canonical.clone(),
        keep_on_exit: true,
        sink: None,
        git: None,
        clock: None,
    });
    let snap_b = mgr_b.snapshot_file(&file, "edit", "edit").unwrap().unwrap();
    fs::write(&file, "v3").unwrap();
    mgr_b.finalise_snapshot(snap_b, b"v3").unwrap();

    let out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .current_dir(&link)
        .env("SEEK_HOME", root.user_root())
        .env_remove("SEEK_SESSIONS_DIR")
        .args(["undo", "--session", &empty_id])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "empty-cwd undo failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(&file).unwrap(), b"v2");
}
