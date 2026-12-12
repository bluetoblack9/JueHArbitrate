use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use arbitrate_core::paths::{ROOT_DIR_NAME, canonical_project_root};
use arbitrate_state::skillmgr::{FetchError, GitFetchRequest, GitFetchResult, GitFetcher};
use arbitrate_tools::callbacks::{
    ApprovalCallback, ApprovalDecision, ApprovalFuture, ApprovalRequest,
};
use arbitrate_tools::cancel::{CancelSource, ExecContext};
use arbitrate_tools::permission::{Kind, Policy, Preference, Workflow};
use arbitrate_tools::registry::{Registry, ToolError};
use arbitrate_tools::tools::skillinstall::{SkillInstallOptions, SkillInstallTools};
use serde_json::{Value, json};

static NEXT_ROOT: AtomicUsize = AtomicUsize::new(0);
const FETCH: &str = r#"{"source":"https://fixture.invalid/repo.git"}"#;

struct Fixture {
    root: PathBuf,
    cwd: PathBuf,
    user_dir: PathBuf,
    fetcher: Arc<Fetcher>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "arbitrate-install-tool-{}-{}",
            std::process::id(),
            NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("project")).unwrap();
        let root = canonical_project_root(&root).unwrap();
        Self {
            cwd: root.join("project"),
            user_dir: root.join("home").join("skills"),
            root,
            fetcher: Arc::new(Fetcher::default()),
        }
    }

    fn registry(&self) -> Registry {
        self.registry_with(self.fetcher.clone())
    }

    fn registry_with(&self, git_fetcher: Arc<dyn GitFetcher>) -> Registry {
        let mut registry = Registry::new();
        let options = SkillInstallOptions {
            cwd: self.cwd.clone(),
            user_skills_dir: self.user_dir.clone(),
            tarball_fetcher: None,
            git_fetcher: Some(git_fetcher),
        };
        for tool in SkillInstallTools::new(options).into_tools() {
            registry.register(tool).unwrap();
        }
        registry
    }

    fn context(&self, pref: Preference) -> ExecContext {
        ExecContext::new(Arc::new(Policy::new(&self.cwd, pref).unwrap()))
    }
}

struct FailingFetcher;

impl GitFetcher for FailingFetcher {
    fn fetch_repo(&self, request: &GitFetchRequest) -> Result<GitFetchResult, FetchError> {
        Err(FetchError::new(format!(
            "synthetic failure in {}",
            request.dest_dir.display()
        )))
    }
}

#[tokio::test]
async fn fetch_failures_omit_private_staging_paths() {
    let fixture = Fixture::new();
    let registry = fixture.registry_with(Arc::new(FailingFetcher));
    let ctx = fixture.context(Preference::Yolo);
    let failure = registry
        .dispatch(&ctx, "skill_fetch", FETCH)
        .await
        .unwrap_err();
    assert_eq!(failure.to_string(), "skill_fetch: source fetch failed");
    assert!(!failure.to_string().contains("arbitrate-skill-staging-"));
    assert!(!fixture.user_dir.exists());
}

struct CancellingFetcher {
    cancel: CancelSource,
    checkout: Mutex<Option<PathBuf>>,
}

impl GitFetcher for CancellingFetcher {
    fn fetch_repo(&self, request: &GitFetchRequest) -> Result<GitFetchResult, FetchError> {
        *self.checkout.lock().unwrap() = Some(request.dest_dir.clone());
        fs::create_dir(&request.dest_dir).unwrap();
        self.cancel.cancel();
        Ok(GitFetchResult {
            checkout_dir: request.dest_dir.clone(),
            resolved_commit: "fixture".into(),
        })
    }
}

#[tokio::test]
async fn cancellation_discards_an_undelivered_stage() {
    let fixture = Fixture::new();
    let (cancel, signal) = CancelSource::new();
    let fetcher = Arc::new(CancellingFetcher {
        cancel,
        checkout: Mutex::new(None),
    });
    let registry = fixture.registry_with(fetcher.clone());
    let ctx = ExecContext::with_cancel(fixture.context(Preference::Yolo).policy().clone(), signal);
    assert!(matches!(
        registry.dispatch(&ctx, "skill_fetch", FETCH).await,
        Err(ToolError::Cancelled(_))
    ));
    let checkout = fetcher.checkout.lock().unwrap().take().unwrap();
    let stage = checkout.parent().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while stage.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("cancelled staging directory was not discarded");
    assert!(!fixture.user_dir.exists());
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Default)]
struct Fetcher {
    calls: AtomicUsize,
    checkout: Mutex<Option<PathBuf>>,
}

impl GitFetcher for Fetcher {
    fn fetch_repo(&self, request: &GitFetchRequest) -> Result<GitFetchResult, FetchError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        *self.checkout.lock().unwrap() = Some(request.dest_dir.clone());
        fs::create_dir(&request.dest_dir).unwrap();
        fs::write(
            request.dest_dir.join("SKILL.md"),
            b"---\nname: example\ndescription: example skill\n---\nfixture body",
        )
        .unwrap();
        Ok(GitFetchResult {
            checkout_dir: request.dest_dir.clone(),
            resolved_commit: "42".into(),
        })
    }
}

struct Approval {
    requests: Mutex<Vec<ApprovalRequest>>,
    decide: Box<dyn Fn(&ApprovalRequest) -> ApprovalDecision + Send + Sync>,
}

impl Approval {
    fn install(
        ctx: &ExecContext,
        decide: impl Fn(&ApprovalRequest) -> ApprovalDecision + Send + Sync + 'static,
    ) -> Arc<Self> {
        let approval = Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            decide: Box::new(decide),
        });
        ctx.policy().set_approval_callback(Some(approval.clone()));
        approval
    }
}

impl ApprovalCallback for Approval {
    fn approve<'a>(&'a self, request: &'a ApprovalRequest) -> ApprovalFuture<'a> {
        self.requests.lock().unwrap().push(request.clone());
        Box::pin(async { Ok((self.decide)(request)) })
    }
}

async fn fetch(registry: &Registry, ctx: &ExecContext) -> Value {
    let raw = registry.dispatch(ctx, "skill_fetch", FETCH).await.unwrap();
    assert!(!raw.contains("arbitrate-skill-staging-"));
    serde_json::from_str(&raw).unwrap()
}

fn commit_args(preview: &Value, scope: &str, force: bool) -> Value {
    json!({"stage_id":preview["stage_id"],"name":preview["name"],"source":preview["source"],"scope":scope,"force":force})
}

#[tokio::test]
async fn stages_then_commits_approved_exact_preview() {
    for scope in ["user", "project"] {
        let fixture = Fixture::new();
        let registry = fixture.registry();
        let ctx = fixture.context(Preference::Ask);
        let approval = Approval::install(&ctx, |_| ApprovalDecision::AllowKindForSession);
        let preview = fetch(&registry, &ctx).await;
        assert_eq!(preview["name"], "example");
        assert_eq!(preview["description"], "example skill");
        assert_eq!(preview["source_type"], "git");
        assert_eq!(preview["files"], json!(["SKILL.md"]));
        assert_eq!(preview["body_preview"], "fixture body");
        assert_eq!(preview["stage_id"].as_str().unwrap().len(), 32);
        assert!(!ctx.policy().always_allowed(Kind::SkillInstall));

        let args = commit_args(&preview, scope, false).to_string();
        let output = registry
            .dispatch(&ctx, "skill_commit", &args)
            .await
            .unwrap();
        assert!(output.contains("/new"));
        let parent = if scope == "user" {
            fixture.user_dir.clone()
        } else {
            fixture.cwd.join(ROOT_DIR_NAME).join("skills")
        };
        let target = canonical_project_root(&parent.join("example")).unwrap();
        assert!(target.join("SKILL.md").is_file());
        assert_eq!(target.join(".install.json").is_file(), scope == "user");
        assert!(
            registry
                .dispatch(&ctx, "skill_commit", &args)
                .await
                .is_err()
        );
        let requests = approval.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].summary.contains("stage"));
        assert_eq!(requests[1].path.as_deref(), Some(target.as_path()));
        assert!(
            requests[1]
                .summary
                .contains("https://fixture.invalid/repo.git")
        );
        assert!(
            requests[1].summary.contains(&target.display().to_string()),
            "approval summary {:?} omitted the installed path {target:?}",
            requests[1].summary
        );
    }
}

#[tokio::test]
async fn rejects_cross_session_or_changed_stage() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    let ctx = fixture.context(Preference::Ask);
    let approval = Approval::install(&ctx, |_| ApprovalDecision::AllowOnce);
    let preview = fetch(&registry, &ctx).await;
    let mut args = commit_args(&preview, "user", false);
    assert!(
        fixture
            .registry()
            .dispatch(&ctx, "skill_commit", &args.to_string())
            .await
            .is_err()
    );
    args["source"] = json!("https://fixture.invalid/other.git");
    assert!(
        registry
            .dispatch(&ctx, "skill_commit", &args.to_string())
            .await
            .is_err()
    );
    args["source"] = preview["source"].clone();
    args["name"] = json!("different");
    assert!(
        registry
            .dispatch(&ctx, "skill_commit", &args.to_string())
            .await
            .is_err()
    );
    assert_eq!(approval.requests.lock().unwrap().len(), 1);
    assert!(!fixture.user_dir.exists());
    let checkout = fixture.fetcher.checkout.lock().unwrap().clone().unwrap();
    fs::write(checkout.parent().unwrap().join("pkg/SKILL.md"), b"tampered").unwrap();
    let args = commit_args(&preview, "user", false).to_string();
    let error = registry
        .dispatch(&ctx, "skill_commit", &args)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("digest"));
    assert!(!error.contains("arbitrate-skill-staging-"));
    assert!(
        registry
            .dispatch(&ctx, "skill_commit", &args)
            .await
            .unwrap_err()
            .to_string()
            .contains("unknown")
    );
}

#[tokio::test]
async fn analyze_and_denial_have_no_install_effect() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    let ctx = fixture.context(Preference::Ask);
    let approval = Approval::install(&ctx, |request| {
        if request.path.is_some() {
            ApprovalDecision::Deny { reason: None }
        } else {
            ApprovalDecision::AllowOnce
        }
    });
    ctx.policy().set_workflow(Workflow::PlanAnalyze);
    assert!(
        registry
            .dispatch(&ctx, "skill_fetch", FETCH)
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(
        registry
            .dispatch(&ctx, "skill_commit", "{}")
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(approval.requests.lock().unwrap().is_empty());
    assert_eq!(fixture.fetcher.calls.load(Ordering::Relaxed), 0);
    ctx.policy().set_workflow(Workflow::None);
    let preview = fetch(&registry, &ctx).await;
    let args = commit_args(&preview, "user", false).to_string();
    assert!(
        registry
            .dispatch(&ctx, "skill_commit", &args)
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(!fixture.root.join("home").exists());
    Approval::install(&ctx, |_| ApprovalDecision::AllowOnce);
    registry
        .dispatch(&ctx, "skill_commit", &args)
        .await
        .unwrap();
}

#[tokio::test]
async fn approval_cannot_retarget_installation() {
    let fixture = Fixture::new();
    fs::create_dir_all(&fixture.user_dir).unwrap();
    let registry = fixture.registry();
    let ctx = fixture.context(Preference::Ask);
    Approval::install(&ctx, |_| ApprovalDecision::AllowOnce);
    let preview = fetch(&registry, &ctx).await;
    let user_dir = fixture.user_dir.clone();
    let moved = user_dir.with_extension("moved");
    Approval::install(&ctx, move |_| {
        fs::rename(&user_dir, &moved).unwrap();
        fs::create_dir(&user_dir).unwrap();
        ApprovalDecision::AllowOnce
    });
    let args = commit_args(&preview, "user", false).to_string();
    assert!(
        registry
            .dispatch(&ctx, "skill_commit", &args)
            .await
            .unwrap_err()
            .to_string()
            .contains("target")
    );
    for dir in [
        &fixture.user_dir,
        Path::new(&fixture.user_dir.with_extension("moved")),
    ] {
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
    }
    Approval::install(&ctx, |_| ApprovalDecision::AllowOnce);
    registry
        .dispatch(&ctx, "skill_commit", &args)
        .await
        .unwrap();
}

#[tokio::test]
async fn stage_and_force_ignore_the_install_session_grant() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    let ctx = fixture.context(Preference::Ask);
    ctx.policy().set_always_allow(Kind::SkillInstall);
    let approval = Approval::install(&ctx, |_| ApprovalDecision::AllowKindForSession);
    let preview = fetch(&registry, &ctx).await;
    registry
        .dispatch(
            &ctx,
            "skill_commit",
            &commit_args(&preview, "user", false).to_string(),
        )
        .await
        .unwrap();
    assert_eq!(approval.requests.lock().unwrap().len(), 1);
    let preview = fetch(&registry, &ctx).await;
    registry
        .dispatch(
            &ctx,
            "skill_commit",
            &commit_args(&preview, "user", true).to_string(),
        )
        .await
        .unwrap();
    let requests = approval.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[2].summary.contains("overwrite"));
}
