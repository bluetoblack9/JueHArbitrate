mod support;

use support::TempRoot;

#[test]
fn worktree_help_precedes_runtime_setup() {
    let root = TempRoot::new("worktree-help");
    for (args, code, stdout, stderr) in [
        (&["worktree"][..], 0, "Usage: arbitrate worktree", ""),
        (&["worktree", "help"], 0, "Usage: arbitrate worktree", ""),
        (&["worktree", "-h"], 0, "Usage: arbitrate worktree", ""),
        (&["worktree", "--help"], 0, "Usage: arbitrate worktree", ""),
        (
            &["worktree", "ls", "-h"],
            1,
            "",
            "arbitrate: flag: help requested",
        ),
        (
            &["worktree", "gc", "--help"],
            1,
            "",
            "arbitrate: flag: help requested",
        ),
        (&["worktree", "other"], 1, "", "arbitrate worktree help"),
    ] {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        for terminal in [false, true] {
            assert!(!arbitrate::cli::is_interactive_invocation(&args, terminal));
        }
        let output = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
            .env("PATH", root.path.join("no-git"))
            .env("SEEK_HOME", root.path.join("home"))
            .current_dir(&root.path)
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        let out = String::from_utf8_lossy(&output.stdout);
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(
            if stdout.is_empty() {
                out.is_empty()
            } else {
                out.contains(stdout)
            },
            "{out}"
        );
        assert!(
            if stderr.is_empty() {
                err.is_empty()
            } else {
                err.contains(stderr)
            },
            "{err}"
        );
    }
    assert!(!root.path.join("home").exists());
}

fn command(root: &TempRoot) -> std::process::Command {
    let mut command = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
    command
        .env("SEEK_HOME", root.path.join("home"))
        .current_dir(&root.path)
        .arg("worktree");
    command
}

fn run(root: &TempRoot, args: &[&str]) -> std::process::Output {
    command(root).args(args).output().unwrap()
}

fn git(root: &TempRoot, args: &[&str]) {
    let out = support::isolated_command("git")
        .env("HOME", &root.path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(&root.path)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
}

#[test]
fn worktree_list_reopens_managed_trees_in_descending_order() {
    use arbitrate_core::paths::{Paths, canonical_project_root};

    let root = TempRoot::new("worktree-list");
    git(&root, &["init", "-q"]);
    git(
        &root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Fixture",
        ],
    );
    let out = run(&root, &["list"]);
    assert!(out.status.success(), "{:?}", out.stderr);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "no arbitrate-managed worktrees in this project\n"
    );
    assert!(!root.path.join("home").exists());

    let project = canonical_project_root(&root.path).unwrap();
    let worktrees = Paths::from_root(project.join("home")).project_worktrees(&project);
    for (id, branch) in [
        ("20260101-010101-aaaaba", "earlier"),
        (
            "20260102-010101-aaaabb",
            "a-branch-that-is-longer-than-the-header-width",
        ),
    ] {
        let path = worktrees.join(id);
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                path.to_str().unwrap(),
            ],
        );
    }
    let decoy = TempRoot::new("worktree-list-decoy");
    git(&decoy, &["init", "-q"]);
    let out = command(&root)
        .env("GIT_DIR", decoy.path.join(".git"))
        .args(["ls", "--", "--bad"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    assert!(out.stderr.is_empty());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(
        lines,
        [
            "WT-ID                   BRANCH                          PATH",
            &format!(
                "20260102-010101-aaaabb  a-branch-that-is-longer-than-the-header-width  {}",
                worktrees.join("20260102-010101-aaaabb").display()
            ),
            &format!(
                "20260101-010101-aaaaba  earlier                         {}",
                worktrees.join("20260101-010101-aaaaba").display()
            ),
        ]
    );
}

#[test]
fn worktree_gc_rejects_invalid_repeats_before_opening_the_repository() {
    let root = TempRoot::new("worktree-gc-parse");
    for (args, message) in [
        (
            &["gc", "--older-than=7d", "--older-than=0"][..],
            "invalid duration",
        ),
        (
            &["gc", "--orphan-after=9223372036854775808ns"],
            "invalid duration",
        ),
        (&["gc", "--orphan-after"], "flag needs an argument"),
        (&["list", "--unknown"], "flag provided but not defined"),
    ] {
        let output = run(&root, args);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(message) && stderr.contains("Usage of worktree"),
            "{stderr}"
        );
    }
    assert!(!root.path.join("home").exists());
}

#[test]
fn worktree_gc_runs_the_orphan_pass_only_for_positive_ages() {
    let root = TempRoot::new("worktree-gc");
    git(&root, &["init", "-q"]);
    let cases = [
        (
            &["gc", "--older-than", "168h", "-orphan-after=-1ns"][..],
            "no discarded refs to prune\n",
        ),
        (
            &["gc", "-older-than=1h30m.5s", "--orphan-after", "1ns"],
            "no discarded refs to prune\nno orphan worktrees to collect\n",
        ),
        (
            &[
                "gc",
                "--older-than=1ns",
                "-older-than=0",
                "--orphan-after=0",
                "stop",
                "--ignored",
            ],
            "no discarded refs to prune\n",
        ),
    ];
    for (args, expected) in cases {
        let output = run(&root, args);
        assert!(output.status.success(), "{args:?}: {:?}", output.stderr);
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    }
}

#[test]
fn worktree_list_reports_runtime_errors_on_stderr() {
    let root = TempRoot::new("worktree-no-repository");
    let output = run(&root, &["list"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("arbitrate: worktree list:"), "{stderr}");
    assert!(!root.path.join("home").exists());
}

#[test]
fn worktree_gc_keeps_the_discard_count_when_the_orphan_pass_fails() {
    let root = TempRoot::new("worktree-gc-partial");
    git(&root, &["init", "-q", "-b", "fixture"]);
    git(
        &root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "Fixture",
        ],
    );
    git(
        &root,
        &[
            "update-ref",
            "refs/arbitrate/discarded/20260101-010101-0000000000000001",
            "HEAD",
        ],
    );
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(if cfg!(windows) { "git.exe" } else { "git" }))
        .find(|candidate| candidate.is_file())
        .expect("real git in PATH");
    let fake_dir = root.path.join("fake-git-bin");
    std::fs::create_dir_all(&fake_dir).unwrap();
    let src = fake_dir.join("git.rs");
    let bin = fake_dir.join(if cfg!(windows) { "git.exe" } else { "git" });
    std::fs::write(
        &src,
        format!(
            r#"use std::process::{{Command, ExitCode}};
fn main() -> ExitCode {{
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "refs/arbitrate/worktrees/") {{
        eprintln!("simulated orphan pass failure");
        return ExitCode::from(128);
    }}
    let status = Command::new({real:?}).args(&args).status().unwrap();
    ExitCode::from(status.code().unwrap_or(1) as u8)
}}
"#,
            real = real_git.to_string_lossy()
        ),
    )
    .unwrap();
    let compiled = std::process::Command::new("rustc")
        .args(["--edition=2024", "-O", "-o"])
        .arg(&bin)
        .arg(&src)
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    // First launch of a freshly compiled git shim can exceed the GC deadline.
    // Check both the shim and its forwarding path before exercising GC.
    let check = support::isolated_command(&bin)
        .arg("--version")
        .output()
        .unwrap();
    assert!(check.status.success(), "{check:?}");
    let output = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("PATH", &fake_dir)
        .env("SEEK_HOME", root.path.join("home"))
        .current_dir(&root.path)
        .args(["worktree", "gc", "--older-than=0", "--orphan-after=1ns"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "pruned 1 discarded ref\n"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("arbitrate: worktree gc: orphan pass:")
            && stderr.contains("simulated orphan pass failure"),
        "{stderr}"
    );
}

#[tokio::test]
async fn worktree_buffered_dispatch_preserves_help_streams() {
    use arbitrate::cli::subcommands::run_captured;

    let (stdout, stderr, error) = run_captured("worktree", &[]).await;
    assert!(stdout.contains("Usage: arbitrate worktree"));
    assert!(stderr.is_empty());
    assert!(error.is_none());

    let (stdout, stderr, error) = run_captured("worktree", &["list".into(), "-h".into()]).await;
    assert!(stdout.is_empty());
    assert_eq!(stderr, "Usage of worktree list:\n");
    assert_eq!(error.as_deref(), Some("flag: help requested"));
}
