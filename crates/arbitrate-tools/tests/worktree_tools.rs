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
    tools::worktree::{EnterWorktree, ExitWorktree, IsolationWorktree, OwnedWorktrees},
    worktree::{Cleanup, Manager},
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
async fn isolation_worktree_owner_blocks_parent_and_sibling_exit_until_settlement() {
    let project = Project::new();
    project.start_git();
    let ctx = ExecContext::new(project.policy(Preference::Yolo));
    let owner = IsolationWorktree::create(project.manager.clone(), &ctx)
        .await
        .unwrap();
    let path = owner.path().to_path_buf();
    let parent = ExitWorktree::new(project.manager.clone());
    assert!(
        parent
            .execute(&ctx, &exit_args(&path, "discard"))
            .await
            .unwrap()
            .contains("worktree is busy")
    );
    let sibling = ExitWorktree::new(project.manager.clone()).with_owned_worktrees(Arc::default());
    assert!(
        sibling
            .execute(&ctx, &exit_args(&path, "keep"))
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(path.exists());
    assert_eq!(owner.settle().await.unwrap(), Cleanup::Cleaned);
    assert!(!path.exists());
}

#[tokio::test]
async fn child_may_exit_its_own_explicit_worktree_but_not_a_parents() {
    let project = Project::new();
    project.start_git();
    let ctx = ExecContext::new(project.policy(Preference::Yolo));
    let (_, cancel) = CancelSource::new();
    let parent = project.manager.create("parent", "", &cancel).await.unwrap();
    let owned = Arc::<OwnedWorktrees>::default();
    let enter = EnterWorktree::new(project.manager.clone()).with_owned_worktrees(owned.clone());
    let exit = ExitWorktree::new(project.manager.clone()).with_owned_worktrees(owned);
    assert!(
        exit.execute(&ctx, &exit_args(&parent.path, "keep"))
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(
        enter
            .execute(&ctx, r#"{"branch":"child"}"#)
            .await
            .unwrap()
            .starts_with("[worktree: created")
    );
    let child = project
        .manager
        .list()
        .into_iter()
        .find(|tree| tree.branch == "child")
        .unwrap();
    assert_eq!(
        exit.execute(&ctx, &exit_args(&child.path, "keep"))
            .await
            .unwrap(),
        "[worktree: cleaned]"
    );
    assert!(!child.path.exists());
    assert!(parent.path.exists());
}

#[tokio::test]
async fn isolation_approval_does_not_inherit_preapproval_and_observes_revocation() {
    struct Revoke(Arc<Policy>);
    impl ApprovalCallback for Revoke {
        fn approve<'a>(&'a self, request: &'a ApprovalRequest) -> ApprovalFuture<'a> {
            assert_eq!(request.kind, "enter_worktree");
            self.0.set_pref(Preference::Deny);
            Box::pin(async { Ok(ApprovalDecision::AllowOnce) })
        }
    }

    let project = Project::new();
    project.start_git();
    let policy = project.policy(Preference::Deny);
    policy.set_workflow(Workflow::PlanExecute);
    policy.set_pre_approved(true);
    let ctx = ExecContext::new(policy.clone());
    let denied = IsolationWorktree::create(project.manager.clone(), &ctx).await;
    assert!(matches!(denied, Err(err) if err.is_denied()));
    policy.set_pref(Preference::Ask);
    policy.set_approval_callback(Some(Arc::new(Revoke(policy.clone()))));
    let revoked = IsolationWorktree::create(project.manager.clone(), &ctx).await;
    assert!(matches!(revoked, Err(err) if err.is_denied()));
    policy.set_approval_callback(None);
    assert_eq!(project.git(&["branch", "--list"]), "* main");
    assert!(!project.paths.root().exists());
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

#[tokio::test]
async fn isolation_worktree_approval_describes_auto_cleanup_and_settle_ignores_deny_and_ask() {
    #[derive(Default)]
    struct AllowEnterOnce(Mutex<Vec<ApprovalRequest>>);
    impl ApprovalCallback for AllowEnterOnce {
        fn approve<'a>(&'a self, request: &'a ApprovalRequest) -> ApprovalFuture<'a> {
            self.0.lock().unwrap().push(request.clone());
            let allow = request.kind == "enter_worktree";
            Box::pin(async move {
                Ok(if allow {
                    ApprovalDecision::AllowOnce
                } else {
                    ApprovalDecision::Deny { reason: None }
                })
            })
        }
    }

    let project = Project::new();
    project.start_git();
    let policy = project.policy(Preference::Ask);
    let callback = Arc::new(AllowEnterOnce::default());
    policy.set_approval_callback(Some(callback.clone()));
    let ctx = ExecContext::new(policy.clone());

    let owner = IsolationWorktree::create(project.manager.clone(), &ctx)
        .await
        .unwrap();
    {
        let requests = callback.0.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].kind, "enter_worktree");
        assert!(
            requests[0].summary.contains("keep changes"),
            "{}",
            requests[0].summary
        );
        assert!(
            requests[0]
                .summary
                .contains("remove clean checkout after the task"),
            "{}",
            requests[0].summary
        );
    }

    policy.set_pref(Preference::Deny);
    assert_eq!(owner.settle().await.unwrap(), Cleanup::Cleaned);
    assert_eq!(callback.0.lock().unwrap().len(), 1);

    policy.set_pref(Preference::Ask);
    let owner_ask = IsolationWorktree::create(project.manager.clone(), &ctx)
        .await
        .unwrap();
    assert_eq!(callback.0.lock().unwrap().len(), 2);
    assert_eq!(owner_ask.settle().await.unwrap(), Cleanup::Cleaned);
    assert_eq!(callback.0.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn isolation_worktree_dirty_settle_keeps_tree_and_releases_ownership_for_parent_exit() {
    let project = Project::new();
    project.start_git();
    let ctx = ExecContext::new(project.policy(Preference::Yolo));
    let owner = IsolationWorktree::create(project.manager.clone(), &ctx)
        .await
        .unwrap();
    let tree_path = owner.path().to_path_buf();
    let tree_branch = owner.branch().to_owned();
    fs::write(tree_path.join("dirty.txt"), "uncommitted change").unwrap();

    assert_eq!(
        owner.settle().await.unwrap(),
        Cleanup::Kept {
            path: tree_path.clone(),
            branch: tree_branch.clone(),
            changes: 1,
        }
    );
    assert!(tree_path.exists());

    let parent = ExitWorktree::new(project.manager.clone());
    assert_eq!(
        parent
            .execute(&ctx, &exit_args(&tree_path, "keep"))
            .await
            .unwrap(),
        format!(
            "[worktree: kept path={} branch={tree_branch} changes=1]",
            tree_path.display()
        )
    );
    let discarded = parent
        .execute(&ctx, &exit_args(&tree_path, "discard"))
        .await
        .unwrap();
    assert!(
        discarded.starts_with(
            "[worktree: discarded changes=1] rescue stash at refs/arbitrate/discarded/"
        ),
        "{discarded}"
    );
    assert!(!tree_path.exists());
}

#[tokio::test]
async fn isolation_worktree_create_in_non_git_dir_returns_execution_error_without_creating_state() {
    let project = Project::new();
    let ctx = ExecContext::new(project.policy(Preference::Yolo));
    let err = match IsolationWorktree::create(project.manager.clone(), &ctx).await {
        Ok(_) => panic!("expected non-git directory to fail"),
        Err(err) => err,
    };
    assert!(matches!(err, ToolError::Execution(_)), "{err}");
    assert!(!project.paths.root().exists());
}

#[tokio::test]
async fn child_exit_worktree_accepts_equivalent_paths_to_own_tree_and_still_rejects_parent_and_sibling()
 {
    let project = Project::new();
    project.start_git();
    let ctx = ExecContext::new(project.policy(Preference::Yolo));
    let (_, cancel) = CancelSource::new();
    let parent = project.manager.create("parent", "", &cancel).await.unwrap();

    let sibling_owned = Arc::<OwnedWorktrees>::default();
    let sibling_enter =
        EnterWorktree::new(project.manager.clone()).with_owned_worktrees(sibling_owned);
    assert!(
        sibling_enter
            .execute(&ctx, r#"{"branch":"sibling"}"#)
            .await
            .unwrap()
            .starts_with("[worktree: created")
    );
    let sibling = project
        .manager
        .list()
        .into_iter()
        .find(|tree| tree.branch == "sibling")
        .unwrap();

    let child_owned = Arc::<OwnedWorktrees>::default();
    let child_enter =
        EnterWorktree::new(project.manager.clone()).with_owned_worktrees(child_owned.clone());
    let child_exit = ExitWorktree::new(project.manager.clone()).with_owned_worktrees(child_owned);

    assert!(
        child_enter
            .execute(&ctx, r#"{"branch":"child-trailing"}"#)
            .await
            .unwrap()
            .starts_with("[worktree: created")
    );
    let child_trailing = project
        .manager
        .list()
        .into_iter()
        .find(|tree| tree.branch == "child-trailing")
        .unwrap();
    let trailing_path = PathBuf::from(format!(
        "{}{}",
        child_trailing.path.display(),
        std::path::MAIN_SEPARATOR
    ));
    assert_eq!(
        child_exit
            .execute(&ctx, &exit_args(&trailing_path, "keep"))
            .await
            .unwrap(),
        "[worktree: cleaned]"
    );
    assert!(!child_trailing.path.exists());

    assert!(
        child_exit
            .execute(&ctx, &exit_args(&parent.path, "keep"))
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(
        child_exit
            .execute(&ctx, &exit_args(&sibling.path, "keep"))
            .await
            .unwrap_err()
            .is_denied()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        assert!(
            child_enter
                .execute(&ctx, r#"{"branch":"child-symlink"}"#)
                .await
                .unwrap()
                .starts_with("[worktree: created")
        );
        let child_symlink = project
            .manager
            .list()
            .into_iter()
            .find(|tree| tree.branch == "child-symlink")
            .unwrap();
        let parent_dir_alias = project.root.join("wt-root-alias");
        symlink(child_symlink.path.parent().unwrap(), &parent_dir_alias).unwrap();

        // Leaf symlinks pointing to even the child's own worktree must be rejected
        // before authorization (including with a trailing slash).
        let leaf_link = project.root.join("own-leaf-link");
        symlink(&child_symlink.path, &leaf_link).unwrap();
        let ask_policy = project.policy(Preference::Ask);
        let prompts = Arc::new(Mutex::new(Vec::new()));
        struct CaptureApproval(Arc<Mutex<Vec<ApprovalRequest>>>);
        impl ApprovalCallback for CaptureApproval {
            fn approve<'a>(&'a self, req: &'a ApprovalRequest) -> ApprovalFuture<'a> {
                self.0.lock().unwrap().push(req.clone());
                Box::pin(async { Ok(ApprovalDecision::AllowOnce) })
            }
        }
        ask_policy.set_approval_callback(Some(Arc::new(CaptureApproval(prompts.clone()))));
        let ask_ctx = ExecContext::new(ask_policy);
        for candidate in [
            leaf_link.clone(),
            PathBuf::from(format!("{}/", leaf_link.display())),
        ] {
            assert!(
                child_exit
                    .execute(&ask_ctx, &exit_args(&candidate, "keep"))
                    .await
                    .unwrap_err()
                    .is_denied()
            );
        }
        assert!(prompts.lock().unwrap().is_empty());

        // Exiting via a symlinked ancestor pins the canonical target in Action.path
        // and removes the canonical entry from OwnedWorktrees.
        let child_alias = parent_dir_alias.join(&child_symlink.id);
        assert_eq!(
            child_exit
                .execute(&ask_ctx, &exit_args(&child_alias, "keep"))
                .await
                .unwrap(),
            "[worktree: cleaned]"
        );
        assert!(!child_symlink.path.exists());
        let recorded = prompts.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0].path.as_deref(),
            Some(child_symlink.path.as_path())
        );
        drop(recorded);
        // After removal, the canonical entry is no longer owned.
        assert!(
            child_exit
                .execute(&ctx, &exit_args(&child_symlink.path, "keep"))
                .await
                .unwrap_err()
                .is_denied()
        );

        let parent_alias = project.root.join("parent-alias");
        symlink(&parent.path, &parent_alias).unwrap();
        assert!(
            child_exit
                .execute(&ctx, &exit_args(&parent_alias, "keep"))
                .await
                .unwrap_err()
                .is_denied()
        );

        let sibling_alias = project.root.join("sibling-alias");
        symlink(&sibling.path, &sibling_alias).unwrap();
        assert!(
            child_exit
                .execute(&ctx, &exit_args(&sibling_alias, "keep"))
                .await
                .unwrap_err()
                .is_denied()
        );
    }

    assert!(parent.path.exists());
    assert!(sibling.path.exists());
}
