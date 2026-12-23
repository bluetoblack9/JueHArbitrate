use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

use arbitrate_core::paths::Paths;
use arbitrate_state::atomic::random_bytes_8;
use arbitrate_tools::{
    callbacks::{ApprovalCallback, ApprovalDecision, ApprovalFuture, ApprovalRequest},
    cancel::{CancelSource, ExecContext},
    permission::{Policy, Preference, Workflow},
    registry::{Registry, Tool, ToolError},
    tools::worktree::{EnterWorktree, ExitWorktree},
    worktree::Manager,
};

struct Project {
    root: PathBuf,
    cwd: PathBuf,
    paths: Paths,
    manager: Arc<Manager>,
}

impl Project {
    fn new() -> Self {
        let suffix = u64::from_le_bytes(random_bytes_8().unwrap());
        let root = std::env::temp_dir().join(format!("arbitrate-worktree-tools-{suffix:x}"));
        let cwd = root.join("source");
        fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(root.join("home"));
        let manager = Arc::new(Manager::new(&paths, &cwd).unwrap());
        Self {
            root,
            cwd,
            paths,
            manager,
        }
    }

    fn start_git(&self) {
        self.git(&["init", "-b", "main"]);
        fs::write(self.cwd.join("tracked"), "base").unwrap();
        self.git(&["add", "tracked"]);
        self.git(&["commit", "-m", "initial"]);
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(&self.cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.autocrlf=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    fn policy(&self, preference: Preference) -> Arc<Policy> {
        Arc::new(Policy::new(&self.cwd, preference).unwrap())
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Default)]
struct Approval(Mutex<Vec<ApprovalRequest>>);

impl ApprovalCallback for Approval {
    fn approve<'a>(&'a self, request: &'a ApprovalRequest) -> ApprovalFuture<'a> {
        self.0.lock().unwrap().push(request.clone());
        let approve = request.kind != "discard_worktree";
        Box::pin(async move {
            Ok(if approve {
                ApprovalDecision::AllowKindForSession
            } else {
                ApprovalDecision::Deny { reason: None }
            })
        })
    }
}

fn exit_args(path: &Path, strategy: &str) -> String {
    serde_json::json!({"path": path, "if_dirty": strategy}).to_string()
}

#[tokio::test]
async fn worktree_tool_permissions_run_before_effects_and_plan_preapproval_does_not_apply() {
    let project = Project::new();
    let tool = Arc::new(EnterWorktree::new(project.manager.clone()));
    let mut registry = Registry::new();
    registry.register(tool.clone()).unwrap();
    let policy = project.policy(Preference::Deny);
    let ctx = ExecContext::new(policy.clone());

    assert!(tool.execute(&ctx, "{}").await.unwrap_err().is_denied());
    policy.set_workflow(Workflow::PlanExecute);
    policy.set_pre_approved(true);
    assert!(tool.execute(&ctx, "{}").await.unwrap_err().is_denied());
    policy.set_pref(Preference::Yolo);
    policy.set_workflow(Workflow::PlanAnalyze);
    assert!(tool.execute(&ctx, "{}").await.unwrap_err().is_denied());
    assert!(
        registry
            .dispatch(&ctx, "enter_worktree", "{}")
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(
        registry
            .dispatch_stream(&ctx, "enter_worktree", "{}", &mut |_| {
                panic!("denied worktree operation cannot stream output")
            })
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(!project.paths.root().exists());
}

#[tokio::test]
async fn worktree_exit_requires_separate_discard_approval_and_checks_strategy_first() {
    let project = Project::new();
    project.start_git();
    let (_, cancel) = CancelSource::new();
    let tree = project.manager.create("topic", "", &cancel).await.unwrap();
    let dirty = tree.path.join("untracked");
    fs::write(&dirty, "preserve").unwrap();

    let policy = project.policy(Preference::Ask);
    let callback = Arc::new(Approval::default());
    policy.set_approval_callback(Some(callback.clone()));
    let ctx = ExecContext::new(policy);
    let tool = ExitWorktree::new(project.manager.clone());

    let invalid = tool
        .execute(&ctx, &exit_args(&tree.path, "invalid"))
        .await
        .unwrap();
    assert!(invalid.starts_with("[worktree: failed reason=cleanup_error]"));
    assert!(callback.0.lock().unwrap().is_empty());
    assert_eq!(
        tool.execute(&ctx, &exit_args(&tree.path, ""))
            .await
            .unwrap(),
        format!(
            "[worktree: kept path={} branch=topic changes=1]",
            tree.path.display()
        )
    );
    assert!(
        tool.execute(&ctx, &exit_args(&tree.path, "discard"))
            .await
            .unwrap_err()
            .is_denied()
    );
    let requests = callback.0.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].kind, "exit_worktree");
    assert_eq!(requests[1].kind, "discard_worktree");
    assert!(requests[1].summary.contains("discard"));
    assert!(
        requests[1]
            .summary
            .contains(&tree.path.to_string_lossy().into_owned())
    );
    assert_eq!(fs::read_to_string(dirty).unwrap(), "preserve");
    assert!(
        project
            .git(&["for-each-ref", "refs/arbitrate/discarded"])
            .is_empty()
    );
}

#[tokio::test]
async fn worktree_tool_wire_results_distinguish_arguments_from_manager_errors() {
    let project = Project::new();
    project.start_git();
    let policy = project.policy(Preference::Yolo);
    let original_cwd = policy.cwd();
    let ctx = ExecContext::new(policy.clone());
    let enter = EnterWorktree::new(project.manager.clone());
    let exit = ExitWorktree::new(project.manager.clone());

    for args in [r#"{"branch":5}"#, r#"{"unknown":true}"#, "[]"] {
        assert!(matches!(
            enter.execute(&ctx, args).await,
            Err(ToolError::InvalidArgs(_))
        ));
    }
    for args in ["{}", r#"{"path":""}"#, r#"{"path":"tree","if_dirty":null}"#] {
        assert!(matches!(
            exit.execute(&ctx, args).await,
            Err(ToolError::InvalidArgs(_))
        ));
    }
    let failure = enter
        .execute(&ctx, r#"{"base":"missing-ref"}"#)
        .await
        .unwrap();
    assert!(failure.starts_with("[worktree: failed reason=create_error] "));
    let created = enter
        .execute(&ctx, r#"{"branch":"topic","base":"HEAD"}"#)
        .await
        .unwrap();
    let tree = project.manager.list().pop().unwrap();
    let base = project.git(&["rev-parse", "HEAD"]);
    assert_eq!(
        created,
        format!(
            "[worktree: created path={} branch=topic base={base}]",
            tree.path.display()
        )
    );
    assert_eq!(
        exit.execute(&ctx, &exit_args(&tree.path, "keep"))
            .await
            .unwrap(),
        "[worktree: cleaned]"
    );
    assert!(!tree.path.exists());

    let (_, cancel) = CancelSource::new();
    let tree = project.manager.create("", "", &cancel).await.unwrap();
    fs::write(tree.path.join("extra"), "rescue").unwrap();
    let result = exit
        .execute(&ctx, &exit_args(&tree.path, "discard"))
        .await
        .unwrap();
    let rescue = project.git(&[
        "for-each-ref",
        "--format=%(refname)",
        "refs/arbitrate/discarded",
    ]);
    assert!(!rescue.is_empty());
    assert_eq!(
        result,
        format!("[worktree: discarded changes=1] rescue stash at {rescue}")
    );
    assert!(!tree.path.exists());
    assert_eq!(policy.cwd(), original_cwd);
}

struct RevokeApproval(std::sync::Weak<Policy>);

impl ApprovalCallback for RevokeApproval {
    fn approve<'a>(&'a self, _: &'a ApprovalRequest) -> ApprovalFuture<'a> {
        Box::pin(async move {
            self.0.upgrade().unwrap().set_pref(Preference::Deny);
            Ok(ApprovalDecision::AllowKindForSession)
        })
    }
}

#[tokio::test]
async fn worktree_mutation_does_not_run_if_approval_changes_policy_generation() {
    let project = Project::new();
    let policy = project.policy(Preference::Ask);
    policy.set_approval_callback(Some(Arc::new(RevokeApproval(Arc::downgrade(&policy)))));
    let ctx = ExecContext::new(policy.clone());
    let tool = EnterWorktree::new(project.manager.clone());

    assert!(tool.execute(&ctx, "{}").await.unwrap_err().is_denied());
    assert!(!project.paths.root().exists());
    assert!(!policy.always_allowed(arbitrate_tools::permission::Kind::EnterWorktree));
}

#[test]
fn discard_action_approval_summary_defaults_to_discard_without_command() {
    use arbitrate_tools::permission::{Action, Display, Kind};

    let req = Action {
        kind: Kind::DiscardWorktree,
        path: Some(PathBuf::from("/tmp/wt")),
        command: None,
        read_only: false,
        display: Display::default(),
    }
    .to_approval_request();
    assert!(req.summary.contains("discard"), "{}", req.summary);
    assert!(!req.summary.contains("keep"), "{}", req.summary);
}

#[tokio::test]
async fn exit_worktree_rejects_whitespace_only_path_before_authorization() {
    struct CountApproval(Arc<Mutex<Vec<String>>>);
    impl ApprovalCallback for CountApproval {
        fn approve<'a>(&'a self, req: &'a ApprovalRequest) -> ApprovalFuture<'a> {
            self.0.lock().unwrap().push(req.summary.clone());
            Box::pin(async { Ok(ApprovalDecision::AllowKindForSession) })
        }
    }

    let project = Project::new();
    let exit = ExitWorktree::new(project.manager.clone());

    for pref in [Preference::Ask, Preference::Deny, Preference::Yolo] {
        let policy = project.policy(pref);
        let prompts = Arc::new(Mutex::new(Vec::new()));
        if pref == Preference::Ask {
            policy.set_approval_callback(Some(Arc::new(CountApproval(prompts.clone()))));
        }
        let ctx = ExecContext::new(policy.clone());
        let err = exit
            .execute(&ctx, r#"{"path":"   \t\n","if_dirty":"discard"}"#)
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)), "{pref:?}: {err}");
        assert!(prompts.lock().unwrap().is_empty(), "{pref:?}");
        assert!(!policy.always_allowed(arbitrate_tools::permission::Kind::ExitWorktree));
        assert!(!policy.always_allowed(arbitrate_tools::permission::Kind::DiscardWorktree));
    }
}
