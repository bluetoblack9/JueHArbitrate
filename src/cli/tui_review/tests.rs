use super::*;
use arbitrate_tools::cancel::CancelSource;
use tempfile::TempDir;

struct Repo {
    dir: TempDir,
    config: TempDir,
}

impl Repo {
    fn new() -> Self {
        let repo = Self {
            dir: tempfile::tempdir().unwrap(),
            config: tempfile::tempdir().unwrap(),
        };
        repo.git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.dir.path().join("code.txt"), "base\n").unwrap();
        repo.git(&["add", "code.txt"]);
        repo.git(&["commit", "-qm", "base"]);
        repo
    }

    fn env(&self) -> Vec<(String, String)> {
        vec![
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            (
                "GIT_CONFIG_GLOBAL".into(),
                self.config.path().join("gitconfig").display().to_string(),
            ),
            ("GIT_AUTHOR_NAME".into(), "Test".into()),
            ("GIT_AUTHOR_EMAIL".into(), "test@example.invalid".into()),
            ("GIT_COMMITTER_NAME".into(), "Test".into()),
            ("GIT_COMMITTER_EMAIL".into(), "test@example.invalid".into()),
        ]
    }

    fn git(&self, args: &[&str]) {
        let output = std::process::Command::new("git")
            .current_dir(self.dir.path())
            .envs(self.env())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn commands(&self, cancel: CancelSignal) -> Commands<'_> {
        let mut commands = Commands::new(self.dir.path(), cancel);
        commands.git_env.extend(self.env());
        commands
    }
}

#[tokio::test]
async fn choices_show_working_tree_only_when_dirty_and_sort_other_branches() {
    let repo = Repo::new();
    repo.git(&["branch", "zeta"]);
    repo.git(&["branch", "alpha"]);
    let (_, cancel) = CancelSource::new();
    let git = repo.commands(cancel);

    let Outcome::Choices(rows) = git.review(Request::default()).await.unwrap() else {
        panic!("branches should be selectable");
    };
    let ids: Vec<_> = rows.into_iter().map(|choice| choice.id).collect();
    assert_eq!(ids, ["branch:alpha", "branch:zeta", "type-branch"]);

    std::fs::write(repo.dir.path().join("note.txt"), "untracked\n").unwrap();
    let Outcome::Choices(rows) = git.review(Request::default()).await.unwrap() else {
        panic!("working tree should be selectable");
    };
    let ids: Vec<_> = rows.into_iter().map(|choice| choice.id).collect();
    assert_eq!(
        ids,
        ["working-tree", "branch:alpha", "branch:zeta", "type-branch"]
    );
}

#[tokio::test]
async fn current_branch_uses_working_tree_status_and_staged_stat_fallback() {
    let repo = Repo::new();
    let (_, cancel) = CancelSource::new();
    let git = repo.commands(cancel);
    let request = Request::parse("/review", "main").unwrap();
    let Outcome::Prompt { text, .. } = git.review(request.clone()).await.unwrap() else {
        panic!("clean current branch should fall back to directory review");
    };
    assert!(text.contains("current working directory"));

    let path = repo.dir.path().join("code.txt");
    std::fs::write(&path, "staged\n").unwrap();
    repo.git(&["add", "code.txt"]);
    std::fs::write(&path, "base\n").unwrap();
    let Outcome::Prompt { text, .. } = git.review(request).await.unwrap() else {
        panic!("changes should produce a prompt");
    };
    assert!(text.contains("MM code.txt"));
    assert!(text.contains("1 file changed"));
}

#[tokio::test]
async fn named_branches_submit_the_three_dot_diff_and_reject_missing_or_empty_diffs() {
    let repo = Repo::new();
    repo.git(&["branch", "base"]);
    let (_, cancel) = CancelSource::new();
    let git = repo.commands(cancel);
    for name in ["base", "missing"] {
        let error = git
            .review(Request::parse("/review", name).unwrap())
            .await
            .unwrap_err();
        assert!(error.contains(name), "{error}");
    }

    std::fs::write(repo.dir.path().join("code.txt"), "base\n新增\n").unwrap();
    repo.git(&["add", "code.txt"]);
    repo.git(&["commit", "-qm", "second"]);
    let request = Request::parse("/code-review", "--fix thorough base").unwrap();
    let Outcome::Prompt { text, notice } = git.review(request).await.unwrap() else {
        panic!("branch diff should produce a prompt");
    };
    assert!(notice.is_none());
    for expected in [
        "Diff against base",
        "1 file changed",
        "+新增",
        "thorough",
        "propose",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
}

#[tokio::test]
async fn directories_without_git_support_generic_review_and_cancellation_wins() {
    let dir = tempfile::tempdir().unwrap();
    let (source, cancel) = CancelSource::new();
    let git = Commands::new(dir.path(), cancel);
    let Outcome::Prompt { text, .. } = git.review(Request::default()).await.unwrap() else {
        panic!("non-repository should start a directory review");
    };
    assert!(text.contains("current working directory"));

    // Explicit branch targets outside a git repo must fail instead of reviewing cwd.
    let err = git
        .review(Request::parse("/review", "main").unwrap())
        .await
        .unwrap_err();
    assert!(err.contains("main"), "{err}");

    source.cancel();
    assert!(
        git.review(Request::default())
            .await
            .unwrap_err()
            .contains("cancelled")
    );
}

#[tokio::test]
async fn github_auth_probe_only_runs_auth_and_degrades_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let gh = dir
        .path()
        .join(format!("gh-test{}", std::env::consts::EXE_SUFFIX));
    let (_, cancel) = CancelSource::new();
    let mut commands = Commands::new(dir.path(), cancel);
    commands.gh = &gh;
    let request = Request::parse("/code-review", "--comment").unwrap();

    let Outcome::Prompt { text, notice } = commands.review(request.clone()).await.unwrap() else {
        panic!("missing gh should still produce a prompt");
    };
    assert!(text.contains("findings in chat") && notice.is_some());
    assert!(!text.contains("inline PR comments"));

    let source = dir.path().join("gh_fixture.rs");
    std::fs::write(
        &source,
        r#"fn main(){
        let args=std::env::args().skip(1).collect::<Vec<_>>();
        if args == ["--fixture-ready"] { return; }
        std::fs::write("gh.args",args.join("\n")+"\n").unwrap();
    }"#,
    )
    .unwrap();
    let status = std::process::Command::new("rustc")
        .arg("--edition=2024")
        .arg(&source)
        .arg("-o")
        .arg(&gh)
        .status()
        .unwrap();
    assert!(status.success());
    // First launch of a newly linked executable may wait for macOS validation.
    // Complete fixture setup before exercising the real five-second probe.
    #[cfg(target_os = "macos")]
    {
        let ready = std::process::Command::new(&gh)
            .current_dir(dir.path())
            .arg("--fixture-ready")
            .status()
            .unwrap();
        assert!(ready.success());
        assert!(!dir.path().join("gh.args").exists());
    }
    let Outcome::Prompt { text, notice } = commands.review(request).await.unwrap() else {
        panic!("authenticated gh should produce a prompt");
    };
    assert!(text.contains("inline PR comments") && notice.is_none());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("gh.args")).unwrap(),
        "auth\nstatus\n"
    );
}

#[tokio::test]
async fn exhausted_process_budget_returns_a_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let (_, cancel) = CancelSource::new();
    let commands = Commands::new(dir.path(), cancel);
    let error = commands.git(&["status"], Duration::ZERO).await.unwrap_err();
    assert!(error.contains("timed out"));
}

#[tokio::test]
async fn oversized_branch_diff_only_includes_stat_and_guidance() {
    let repo = Repo::new();
    repo.git(&["branch", "base"]);
    std::fs::write(repo.dir.path().join("code.txt"), "密".repeat(100_000)).unwrap();
    repo.git(&["commit", "-qam", "large"]);
    let (_, cancel) = CancelSource::new();
    let Outcome::Prompt { text, .. } = repo
        .commands(cancel)
        .review(Request::parse("/review", "base").unwrap())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(text.contains("too large") && text.contains("code.txt"));
    assert!(!text.contains("密"));
}

#[tokio::test]
async fn diff_with_whitespace_run_past_budget_followed_by_content_is_truncated() {
    let repo = Repo::new();
    repo.git(&["branch", "base"]);
    // Place ~14,900 bytes of diff content, then >128 spaces, then trailing non-whitespace
    // so the trimmed diff exceeds MAX_DIFF_BYTES without dropping or corrupting the tail.
    let mut content = "a".repeat(14_850);
    content.push('\n');
    content.push_str(&" ".repeat(200));
    content.push_str("\nTAIL_MARKER\n");
    std::fs::write(repo.dir.path().join("code.txt"), content).unwrap();
    repo.git(&["commit", "-qam", "whitespace-run"]);
    let (_, cancel) = CancelSource::new();
    let Outcome::Prompt { text, .. } = repo
        .commands(cancel)
        .review(Request::parse("/review", "base").unwrap())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(
        text.contains("too large") && text.contains("code.txt"),
        "{text}"
    );
    assert!(!text.contains("TAIL_MARKER"));
}
