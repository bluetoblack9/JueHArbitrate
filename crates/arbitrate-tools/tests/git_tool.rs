use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use arbitrate_core::paths::canonical_project_root;
use arbitrate_tools::cancel::{CancelSource, ExecContext};
use arbitrate_tools::permission::{Policy, Preference, Workflow};
use arbitrate_tools::registry::{Registry, ToolError};
use arbitrate_tools::tools::git::{Git, GitExecutor, GitFuture, GitOutput, GitRequest};
use serde_json::json;

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "arbitrate-git-tool-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(canonical_project_root(&path).unwrap())
    }
    fn ctx(&self) -> ExecContext {
        ExecContext::new(Arc::new(Policy::new(&self.0, Preference::Deny).unwrap()))
    }
    fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[derive(Default)]
struct Spy(Mutex<Vec<GitRequest>>);
impl GitExecutor for Spy {
    fn execute(&self, request: GitRequest) -> GitFuture<'_> {
        self.0.lock().unwrap().push(request);
        Box::pin(async {
            Ok(GitOutput {
                success: true,
                stdout: b"fixture\n".to_vec(),
                stderr: Vec::new(),
                truncated: false,
            })
        })
    }
}
fn registry(tool: Git) -> Registry {
    let mut registry = Registry::new();
    registry.register(Arc::new(tool)).unwrap();
    registry
}

#[tokio::test]
async fn audits_final_argv_and_rejects_ambiguous_modes_before_execution() {
    let fixture = Fixture::new();
    let spy = Arc::new(Spy::default());
    let registry = registry(Git::with_executor(spy.clone()));
    let ctx = fixture.ctx();
    ctx.policy().set_workflow(Workflow::PlanAnalyze);
    let valid: &[(&str, &[&str])] = &[
        (
            "log",
            &[
                "log",
                "--oneline",
                "-n",
                "5",
                "HEAD~5..HEAD",
                "--",
                "a b.txt",
            ],
        ),
        ("diff", &["--stat", "main...feature", "--", "dir/file"]),
        ("show", &["HEAD:dir/file"]),
        ("status", &["--porcelain=v2", "-uno"]),
        ("blame", &["-L", "2,7", "HEAD", "--", "file"]),
        ("branch", &["--list", "release/*"]),
        ("tag", &["--list", "v*"]),
        ("rev-parse", &["--verify", "HEAD"]),
        ("ls-files", &["--stage", "--", "a"]),
        ("ls-tree", &["-r", "HEAD", "--", "dir"]),
        ("cat-file", &["-p", "HEAD:dir/file"]),
        ("shortlog", &["-s", "-n", "HEAD"]),
        ("describe", &["--tags", "HEAD"]),
        ("reflog", &["show", "-n", "3", "HEAD"]),
    ];
    for (subcommand, args) in valid {
        let out = registry
            .dispatch(
                &ctx,
                "git",
                &json!({"subcommand":subcommand,"args":args}).to_string(),
            )
            .await
            .unwrap();
        assert!(out.contains("fixture"));
        if *subcommand == "log" {
            assert!(out.contains("dropped"));
        }
    }
    let bad: &[(&str, &[&str])] = &[
        ("commit", &[]),
        ("log", &["-c", "a=b"]),
        ("log", &["-C", "elsewhere"]),
        ("log", &["--exec-path=elsewhere"]),
        ("log", &["--git-dir=elsewhere"]),
        ("log", &["--work-tree=elsewhere"]),
        ("log", &["--output=x"]),
        ("log", &["--no-unknown"]),
        ("log", &["-n"]),
        ("log", &["-n", "--oneline"]),
        ("log", &["--", "../outside"]),
        ("log", &["--", "C:\\outside"]),
        ("diff", &["--no-index", "a", "b"]),
        ("diff", &["--ext-diff"]),
        ("show", &["HEAD:../outside"]),
        ("branch", &["new-branch"]),
        ("branch", &["--delete", "old"]),
        ("branch", &["-D", "old"]),
        ("branch", &["--force", "old"]),
        ("tag", &["new-tag", "HEAD"]),
        ("tag", &["-d", "old"]),
        ("cat-file", &["--filters", "HEAD:thing"]),
        ("cat-file", &["--batch"]),
        ("reflog", &["expire"]),
        ("reflog", &["delete", "HEAD"]),
        ("rev-parse", &["--parseopt"]),
        ("ls-remote", &["origin"]),
    ];
    for (subcommand, args) in bad {
        assert!(
            registry
                .dispatch(
                    &ctx,
                    "git",
                    &json!({"subcommand":subcommand,"args":args}).to_string()
                )
                .await
                .is_err(),
            "{subcommand} {args:?}"
        );
    }
    let calls = spy.0.lock().unwrap();
    assert_eq!(calls.len(), valid.len());
    assert!(
        calls[0].argv.ends_with(
            &[
                "log",
                "--no-ext-diff",
                "--no-textconv",
                "--oneline",
                "-n",
                "5",
                "HEAD~5..HEAD",
                "--",
                "a b.txt",
            ]
            .map(str::to_owned)
        )
    );
    assert_eq!(calls[0].cwd, fixture.0);
    assert!(
        calls[0]
            .env
            .iter()
            .any(|(name, value)| name == "GIT_OPTIONAL_LOCKS" && value == "0")
    );
    assert!(
        calls[0]
            .env
            .iter()
            .any(|(name, value)| name == "GIT_ALLOW_PROTOCOL" && value.is_empty())
    );
}

#[tokio::test]
async fn remote_query_requires_execution_workflow_and_cancel_prevents_spawn() {
    let fixture = Fixture::new();
    let spy = Arc::new(Spy::default());
    let registry = registry(Git::with_executor(spy.clone()));
    let ctx = fixture.ctx();
    let remote = r#"{"subcommand":"ls-remote","args":["--heads","origin","main"]}"#;
    assert!(
        registry
            .dispatch(&ctx, "git", remote)
            .await
            .unwrap_err()
            .is_denied()
    );
    ctx.policy().set_workflow(Workflow::PlanExecute);
    let (cancel, signal) = CancelSource::new();
    let ctx = ExecContext::with_cancel(ctx.policy().clone(), signal);
    registry.dispatch(&ctx, "git", remote).await.unwrap();
    for args in [
        json!(["--upload-pack=elsewhere", "origin"]),
        json!(["--exec=elsewhere", "origin"]),
        json!(["file:///elsewhere"]),
    ] {
        let raw = json!({ "subcommand": "ls-remote", "args": args });
        assert!(
            registry
                .dispatch(&ctx, "git", &raw.to_string())
                .await
                .is_err()
        );
    }
    cancel.cancel();
    assert!(matches!(
        registry
            .dispatch(&ctx, "git", r#"{"subcommand":"status"}"#)
            .await,
        Err(ToolError::Cancelled(_))
    ));
    let calls = spy.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].cancel.as_ref().unwrap().is_cancelled());
    assert!(matches!(
        calls[0].check_before_spawn(),
        Err(ToolError::Cancelled(_))
    ));
}

#[tokio::test]
async fn local_git_preserves_index_worktree_and_references_and_rejects_helpers() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let fixture = Fixture::new();
    fixture.git(&["init", "--template="]);
    fixture.git(&["symbolic-ref", "HEAD", "refs/heads/fixture"]);
    fixture.git(&["config", "user.name", "Fixture"]);
    fixture.git(&["config", "user.email", "fixture@invalid"]);
    fixture.git(&["config", "commit.gpgsign", "false"]);
    fs::write(fixture.0.join("source"), b"before\n").unwrap();
    fixture.git(&["add", "source"]);
    fixture.git(&["commit", "-m", "fixture"]);
    fs::write(fixture.0.join("source"), b"after\n").unwrap();
    let metadata = fixture.0.join(".git");
    let paths = [
        fixture.0.join("source"),
        metadata.join("index"),
        metadata.join("HEAD"),
        metadata.join("refs/tags/v1"),
        metadata.join("refs/heads/fixture"),
    ];
    fixture.git(&["tag", "v1"]);
    fixture.git(&["config", "core.fsmonitor", "true"]);
    let before: Vec<_> = paths.iter().map(|path| fs::read(path).unwrap()).collect();

    let ctx = fixture.ctx();
    ctx.policy().set_workflow(Workflow::PlanAnalyze);
    let registry = registry(Git::new());
    for (raw, expected) in [
        (r#"{"subcommand":"status","args":["--short"]}"#, "source"),
        (r#"{"subcommand":"diff","args":["--","source"]}"#, "+after"),
        (r#"{"subcommand":"log","args":["--oneline"]}"#, "fixture"),
        (
            r#"{"subcommand":"log","args":["--format","%s"]}"#,
            "fixture",
        ),
        (r#"{"subcommand":"show","args":["HEAD:source"]}"#, "before"),
        (
            r#"{"subcommand":"blame","args":["HEAD","--","source"]}"#,
            "before",
        ),
        (
            r#"{"subcommand":"branch","args":["--list","fixt*"]}"#,
            "fixture",
        ),
        (r#"{"subcommand":"tag","args":["-l","v*"]}"#, "v1"),
        (
            r#"{"subcommand":"rev-parse","args":["--verify","HEAD"]}"#,
            "",
        ),
        (
            r#"{"subcommand":"ls-files","args":["--stage","--","source"]}"#,
            "source",
        ),
        (
            r#"{"subcommand":"ls-tree","args":["-r","HEAD","--","source"]}"#,
            "source",
        ),
        (
            r#"{"subcommand":"cat-file","args":["-p","HEAD:source"]}"#,
            "before",
        ),
        (
            r#"{"subcommand":"shortlog","args":["-s","-n","HEAD"]}"#,
            "Fixture",
        ),
        (
            r#"{"subcommand":"describe","args":["--tags","HEAD"]}"#,
            "v1",
        ),
        (
            r#"{"subcommand":"reflog","args":["show","-n","1","HEAD"]}"#,
            "fixture",
        ),
    ] {
        let out = registry
            .dispatch(&ctx, "git", raw)
            .await
            .unwrap_or_else(|err| panic!("{raw}: {err}"));
        assert!(!out.is_empty(), "{raw}");
        assert!(out.contains(expected), "{out}");
    }
    assert_eq!(
        paths
            .iter()
            .map(|path| fs::read(path).unwrap())
            .collect::<Vec<_>>(),
        before
    );

    fixture.git(&["config", "filter.untrusted.clean", "should-never-run"]);
    fs::write(
        fixture.0.join(".gitattributes"),
        b"source filter=untrusted\n",
    )
    .unwrap();
    let result = registry
        .dispatch(&ctx, "git", r#"{"subcommand":"diff"}"#)
        .await
        .unwrap_err();
    assert!(result.to_string().contains("configuration"), "{result}");
}

#[tokio::test]
async fn output_caps_query_lines_and_single_line_bytes() {
    struct Output(&'static [u8], usize);
    impl GitExecutor for Output {
        fn execute(&self, _: GitRequest) -> GitFuture<'_> {
            let stdout = self.0.repeat(self.1);
            Box::pin(async move {
                Ok(GitOutput {
                    stdout,
                    stderr: Vec::new(),
                    success: true,
                    truncated: false,
                })
            })
        }
    }
    let fixture = Fixture::new();
    let ctx = fixture.ctx();
    let line_registry = registry(Git::with_executor(Arc::new(Output(b"row\n", 600))));
    for (arg, expected) in [("", 100), (r#","max_lines":800"#, 500)] {
        let out = line_registry
            .dispatch(&ctx, "git", &format!(r#"{{"subcommand":"status"{arg}}}"#))
            .await
            .unwrap();
        assert_eq!(out.lines().filter(|line| *line == "row").count(), expected);
        assert!(out.contains("truncated"));
    }
    let long_line_registry = registry(Git::with_executor(Arc::new(Output(
        "😀".as_bytes(),
        32_768,
    ))));
    let out = long_line_registry
        .dispatch(&ctx, "git", r#"{"subcommand":"status"}"#)
        .await
        .unwrap();
    assert!(out.len() <= 64 * 1024);
    assert!(out.contains("truncated"));

    let spacing_registry = registry(Git::with_executor(Arc::new(Output(b"one\n\ntwo\n", 1))));
    let out = spacing_registry
        .dispatch(&ctx, "git", r#"{"subcommand":"status"}"#)
        .await
        .unwrap();
    assert_eq!(out, "one\n\ntwo");
}
