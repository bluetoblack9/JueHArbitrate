mod support;
use support::*;

#[test]
fn temp_roots_isolated_and_cleaned() {
    let path_a;
    {
        let a = TempRoot::new("iso-a");
        let b = TempRoot::new("iso-b");
        assert_ne!(a.user_root(), b.user_root());
        assert!(a.project("p1").is_dir());
        path_a = a.path.clone();
        let (k, v) = a.seek_home_env();
        assert_eq!(k, "SEEK_HOME");
        assert_eq!(v, a.user_root().to_string_lossy());
    }
    assert!(!path_a.exists(), "Drop 必须清理临时根");
}

#[test]
fn fixed_clock_deterministic() {
    let mut c = FixedClock {
        epoch_secs: 1_700_000_000,
    };
    assert_eq!(c.now(), 1_700_000_000);
    c.advance(3600);
    assert_eq!(c.now(), 1_700_003_600);
    assert_eq!(fixed_id("sess", 3), "sess-000003");
}

#[test]
fn recording_runner_captures_env_without_real_exec() {
    let mut r = RecordingRunner::new(StubOutput {
        status: 0,
        stdout: "ok".into(),
        stderr: String::new(),
    });
    let out = r.run(
        "git",
        &["status".into()],
        &[("SEEK_HOME".into(), "/tmp/fake".into())],
    );
    assert_eq!(out.stdout, "ok");
    assert_eq!(r.calls.len(), 1);
    assert_eq!(r.calls[0].program, "git");
    assert_eq!(r.calls[0].env[0], ("SEEK_HOME".into(), "/tmp/fake".into()));
}

#[test]
fn temp_root_canonical_project_and_tree_snapshot_detect_any_mutation() {
    let root = TempRoot::new("support-snap");

    // 根目录缺失（None）与新建空根目录（Some({})）必须可区分
    let uncreated = root.path.join("not-yet-created");
    assert_eq!(snapshot_tree(&uncreated), None);
    std::fs::create_dir(&uncreated).unwrap();
    let created_empty = snapshot_tree(&uncreated);
    assert!(created_empty.as_ref().is_some_and(|m| m.is_empty()));
    assert_ne!(None, created_empty);

    let project = root.project_canonical("repo");
    let a = project.join("a.txt");
    std::fs::write(&a, b"before").unwrap();

    let before = snapshot_tree(&project).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(
        before.values().next().unwrap(),
        &FsEntry::File(b"before".to_vec())
    );

    // 无改动时快照完全相等
    assert_eq!(Some(before.clone()), snapshot_tree(&project));

    // 修改文件内容被捕获
    std::fs::write(&a, b"after").unwrap();
    let after_edit = snapshot_tree(&project).unwrap();
    assert_ne!(before, after_edit);

    // 新建空子目录同样被捕获（防止 `--no-save` 或只读命令静默建空目录漏检）
    let empty_dir = project.join(".arbitrate");
    std::fs::create_dir_all(&empty_dir).unwrap();
    let after_empty_dir = snapshot_tree(&project).unwrap();
    assert_ne!(after_edit, after_empty_dir);
    assert_eq!(
        after_empty_dir.get(std::path::Path::new(".arbitrate")),
        Some(&FsEntry::Dir)
    );

    let (home_uncreated_key, home_uncreated_val) = root.seek_home_uncreated_env();
    assert_eq!(home_uncreated_key, "SEEK_HOME");
    assert_eq!(
        snapshot_tree(std::path::Path::new(&home_uncreated_val)),
        None
    );

    let (uncreated_key, uncreated_val) = root.seek_sessions_dir_uncreated_env();
    assert_eq!(uncreated_key, "SEEK_SESSIONS_DIR");
    assert_eq!(snapshot_tree(std::path::Path::new(&uncreated_val)), None);

    let (sessions_key, sessions_val) = root.seek_sessions_dir_env();
    assert_eq!(sessions_key, "SEEK_SESSIONS_DIR");
    assert!(
        snapshot_tree(std::path::Path::new(&sessions_val))
            .as_ref()
            .is_some_and(|m| m.is_empty())
    );
}

#[test]
fn scripted_runner_tracks_zero_calls_and_ordered_outputs() {
    let mut runner = ScriptedRunner::new(
        vec![
            StubOutput {
                status: 0,
                stdout: "first\n".into(),
                stderr: String::new(),
            },
            StubOutput {
                status: 2,
                stdout: String::new(),
                stderr: "denied\n".into(),
            },
        ],
        StubOutput {
            status: 1,
            stdout: String::new(),
            stderr: "exhausted".into(),
        },
    );
    runner.assert_zero_calls();

    let out1 = runner.run("git", &["status".into()], &[]);
    let out2 = runner.run("git", &["log".into()], &[]);
    let out3 = runner.run("git", &["diff".into()], &[]);
    assert_eq!(out1.status, 0);
    assert_eq!(out1.stdout, "first\n");
    assert_eq!(out2.status, 2);
    assert_eq!(out2.stderr, "denied\n");
    assert_eq!(out3.stderr, "exhausted");
    assert_eq!(runner.call_count(), 3);
    assert_eq!(runner.calls()[1].args, vec!["log"]);
}
