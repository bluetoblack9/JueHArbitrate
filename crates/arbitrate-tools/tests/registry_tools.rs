use std::path::Path;
use std::sync::Arc;

use arbitrate_core::paths::Paths;
use arbitrate_deepseek::Client;
use arbitrate_state::{memory::ProjectMemory, skill::SkillSet};
use arbitrate_tools::{
    askuser, bgjob,
    cancel::{CancelSource, ExecContext},
    lspclient,
    permission::{Policy, Preference, Workflow},
    registry::{Registry, assert_no_tool_streams_and_is_read_only},
    tools::{
        BuiltinDependencies, DeepSeekTools, MemoryDependencies, SessionOptions, SessionToolError,
        apply_tools_whitelist, assemble_session, bash, grep::Grep, listdir::ListDir, plan, propose,
        skillinstall,
    },
};

struct Sink;
impl propose::Sink for Sink {
    fn approved(&self, _: &[String], _: bool) {}
    fn adjust_requested(&self, _: &str) {}
    fn cancelled(&self) {}
}

fn dependencies(cwd: &Path, deepseek: bool, observe: bool) -> BuiltinDependencies {
    let paths = Paths::from_root(cwd.join("config-directory-for-test"));
    BuiltinDependencies {
        worktrees: None,
        ask_user: Arc::new(askuser::Policy::new(askuser::Mode::Disabled)),
        proposal_sink: Arc::new(Sink),
        proposal: propose::Options::default(),
        plan: Arc::new(plan::Plan::new(None)),
        jobs: Arc::new(bgjob::Manager::new()),
        lsp: Arc::new(lspclient::Manager::new(cwd)),
        bash: bash::BashOptions::default(),
        skills: Arc::new(SkillSet::new()),
        skill_stats: None,
        skill_install: skillinstall::SkillInstallOptions {
            cwd: cwd.into(),
            user_skills_dir: paths.root().join("skills"),
            tarball_fetcher: None,
            git_fetcher: None,
        },
        memory: MemoryDependencies {
            project: observe
                .then(|| Arc::new(ProjectMemory::load_or_create(&paths, cwd, 0).unwrap())),
            clock: Arc::new(|| 0),
            enqueue: observe.then(|| Arc::new(|_: &ExecContext, _| {}) as _),
        },
        deepseek: deepseek.then(|| DeepSeekTools {
            client: Arc::new(Client::new("fixture-key".into()).unwrap()),
            cost: None,
            fim_model: String::new(),
            think_settings: Arc::new(Default::default),
        }),
    }
}

#[tokio::test]
async fn abandoned_write_waiting_for_checkpoint_is_drained_by_session() {
    use arbitrate_state::checkpoint::{CheckpointConfig, CheckpointManager};
    use std::time::Duration;

    let fixture = TestDirectory::new();
    let cwd = &fixture.0;
    let (_source, cancel) = CancelSource::new();
    let ctx = ExecContext::new(Arc::new(Policy::new(cwd, Preference::Yolo).unwrap()));
    let manager = Arc::new(CheckpointManager::new(CheckpointConfig {
        root: cwd.join("state"),
        session_id: "20261212-120000-0123456789abcdef".into(),
        project_abs: cwd.clone(),
        cwd: cwd.clone(),
        keep_on_exit: true,
        sink: None,
        git: None,
        clock: None,
    }));
    let mut deps = dependencies(cwd, false, false);
    deps.bash.checkpoint = Some(manager.clone());
    let tools = assemble_session(
        Registry::new(),
        deps,
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    let holder = cwd.join("holder");
    std::fs::write(&holder, "unchanged").unwrap();
    let held = manager
        .snapshot_file(&holder, "write", "lock-holder")
        .unwrap()
        .unwrap();
    let mut dispatch = Box::pin(tools.registry().dispatch(
        &ctx,
        "write",
        r#"{"path":"abandoned.txt","content":"unexpected"}"#,
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(75), &mut dispatch)
            .await
            .is_err()
    );
    drop(dispatch);
    manager.cancel_snapshot(held).unwrap();
    let warnings = tokio::time::timeout(Duration::from_secs(5), tools.shutdown())
        .await
        .unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("cancelled"), "{warnings:?}");
    assert!(!cwd.join("abandoned.txt").exists());
    assert_eq!(manager.file_events().unwrap().len(), 1);
    assert!(tools.shutdown().await.is_empty());
}

#[tokio::test]
async fn shutdown_rejects_new_file_changes() {
    let fixture = TestDirectory::new();
    let (_source, cancel) = CancelSource::new();
    let policy = Arc::new(Policy::new(&fixture.0, Preference::Yolo).unwrap());
    let ctx = ExecContext::new(policy);
    let tools = assemble_session(
        Registry::new(),
        dependencies(&fixture.0, false, false),
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    assert!(tools.shutdown().await.is_empty());
    let result = tools
        .registry()
        .dispatch(
            &ctx,
            "write",
            r#"{"path":"after-close.txt","content":"unexpected"}"#,
        )
        .await;
    assert!(result.is_err(), "{result:?}");
    assert!(!fixture.0.join("after-close.txt").exists());
}

#[tokio::test]
async fn all_builtin_schemas_and_meta() {
    let fixture = TestDirectory::new();
    let (_source, cancel) = CancelSource::new();
    let mut deps = dependencies(&fixture.0, true, true);
    deps.worktrees = Some(Arc::new(
        arbitrate_tools::worktree::Manager::new(
            &Paths::from_root(fixture.0.join("config-directory-for-test")),
            &fixture.0,
        )
        .unwrap(),
    ));
    let tools = assemble_session(
        Registry::new(),
        deps,
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    let names = [
        "Skill",
        "ask_user",
        "bash",
        "edit",
        "enter_worktree",
        "exit_worktree",
        "fim_complete",
        "git",
        "grep",
        "list_dir",
        "memory_amend",
        "memory_archive",
        "memory_observe",
        "memory_recall",
        "memory_remember",
        "monitor",
        "plan",
        "propose",
        "read",
        "references",
        "skill_commit",
        "skill_fetch",
        "think",
        "web_search",
        "webfetch",
        "write",
    ];
    let registry = tools.registry();
    assert_eq!(registry.names(), names);
    assert!(registry.is_frozen());
    assert_no_tool_streams_and_is_read_only(registry).unwrap();
    for (spec, name) in registry.wire().iter().zip(names) {
        assert_eq!(spec.name, name);
        assert!(spec.schema.is_object());
        let meta = registry.meta(name).unwrap();
        assert_eq!(meta.supports_streaming, name == "think");
        assert_eq!(
            meta.is_read_only,
            matches!(
                name,
                "git" | "grep" | "list_dir" | "read" | "references" | "web_search" | "webfetch"
            )
        );
    }
    assert!(tools.shutdown().await.is_empty());
}

#[tokio::test]
async fn tool_availability_by_lane_and_session_mode() {
    let fixture = TestDirectory::new();
    let (_source, cancel) = CancelSource::new();
    let regular = assemble_session(
        Registry::new(),
        dependencies(&fixture.0, false, true),
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    let registry = regular.registry();
    for name in [
        "memory_recall",
        "memory_remember",
        "memory_archive",
        "memory_amend",
        "webfetch",
    ] {
        assert!(registry.contains(name));
    }
    for name in ["memory_observe", "think", "fim_complete", "web_search"] {
        assert!(!registry.contains(name));
    }
    let options = SessionOptions {
        save: false,
        webfetch: None,
        web_search: false,
        ..SessionOptions::default()
    };
    let no_save = assemble_session(
        Registry::new(),
        dependencies(&fixture.0, true, true),
        options,
        None,
        &cancel,
    )
    .await
    .unwrap();
    let registry = no_save.registry();
    assert_eq!(registry.len(), 17);
    assert!(registry.contains("think") && registry.contains("fim_complete"));
    assert!(
        registry
            .names()
            .iter()
            .all(|name| !name.starts_with("memory_") && !name.starts_with("web"))
    );
}

#[tokio::test]
async fn no_save_keeps_explicit_tools_without_automatic_state_writes() {
    use arbitrate_state::checkpoint::{CheckpointConfig, CheckpointManager};
    use arbitrate_state::skill::parse;
    use arbitrate_state::skillstats::StatsWriter;
    use arbitrate_tools::tools::skill::Env;

    let fixture = TestDirectory::new();
    let cwd = &fixture.0;
    let mut deps = dependencies(cwd, false, false);
    let mut skills = SkillSet::new();
    skills.add(
        parse(
            b"---\nname: fixture\ndescription: example\n---\nfixture body",
            "test:fixture",
        )
        .unwrap(),
    );
    deps.skills = Arc::new(skills);
    let stats = cwd.join("stats.jsonl");
    deps.skill_stats = Some((
        Arc::new(StatsWriter::new(stats.clone())),
        Arc::new(|| Env {
            ts: 5,
            session_id: "fixture".into(),
            project_id: "project".into(),
            model: "model".into(),
            provider: "provider".into(),
        }),
    ));
    let state = cwd.join("checkpoint-state");
    deps.bash.checkpoint = Some(Arc::new(CheckpointManager::new(CheckpointConfig {
        root: state.clone(),
        session_id: "20261212-000000-0000000000000001".into(),
        project_abs: cwd.clone(),
        cwd: cwd.clone(),
        keep_on_exit: true,
        sink: None,
        git: None,
        clock: None,
    })));
    let (_, cancel) = CancelSource::new();
    let options = SessionOptions {
        save: false,
        ..SessionOptions::default()
    };
    let tools = assemble_session(Registry::new(), deps, options, None, &cancel)
        .await
        .unwrap();
    let ctx = ExecContext::new(Arc::new(Policy::new(cwd, Preference::Deny).unwrap()));
    let skill = tools
        .registry()
        .dispatch(&ctx, "Skill", r#"{"name":"fixture"}"#)
        .await
        .unwrap();
    assert!(skill.ends_with("fixture body"));
    tools
        .registry()
        .dispatch(&ctx, "write", r#"{"path":"explicit","content":"fixture"}"#)
        .await
        .unwrap();
    assert_eq!(std::fs::read(cwd.join("explicit")).unwrap(), b"fixture");
    assert!(!stats.exists());
    assert!(!state.exists());
}

#[tokio::test]
async fn repeat_guard_and_observation_are_per_session() {
    let fixture = TestDirectory::new();
    let path = fixture.0.join("fixture.txt");
    std::fs::write(&path, "health check\n").unwrap();
    let (_source, cancel) = CancelSource::new();
    let first = assemble_session(
        Registry::new(),
        dependencies(&fixture.0, false, false),
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    let second = assemble_session(
        Registry::new(),
        dependencies(&fixture.0, false, false),
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    let policy = Arc::new(Policy::new(&fixture.0, Preference::Deny).unwrap());
    let ctx = ExecContext::new(policy.clone());
    let read = r#"{"path":"fixture.txt"}"#;
    for i in 1..=3 {
        let result = first.registry().dispatch(&ctx, "read", read).await.unwrap();
        assert_eq!(result.contains("[repeat-guard]"), i == 3);
    }
    let write = r#"{"path":"fixture.txt","content":"different"}"#;
    assert!(
        second
            .registry()
            .dispatch(&ctx, "write", write)
            .await
            .is_err()
    );
    assert!(
        !second
            .registry()
            .dispatch(&ctx, "read", read)
            .await
            .unwrap()
            .contains("[repeat-guard]")
    );
    policy.set_workflow(Workflow::PlanAnalyze);
    let denied = first
        .registry()
        .dispatch(&ctx, "write", write)
        .await
        .unwrap_err();
    assert!(denied.is_denied());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "health check\n");
}

#[tokio::test]
async fn whitelist_validation_preserves_registry_on_error_and_freezes_only_on_success() {
    let mut registry = Registry::new();
    registry.register(Arc::new(Grep)).unwrap();
    registry.register(Arc::new(ListDir)).unwrap();
    let error = apply_tools_whitelist(&mut registry, "  grep, agent, absent, grep ").unwrap_err();
    let SessionToolError::UnknownTools { unknown, available } = error else {
        panic!("expected unknown tools");
    };
    assert_eq!(unknown, ["absent", "agent"]);
    assert_eq!(available, ["grep", "list_dir"]);
    assert_eq!(registry.names(), ["grep", "list_dir"]);
    let fixture = TestDirectory::new();
    let (_source, cancel) = CancelSource::new();
    let options = SessionOptions {
        whitelist: " grep, , grep, read ",
        ..SessionOptions::default()
    };
    let tools = assemble_session(
        Registry::new(),
        dependencies(&fixture.0, false, false),
        options,
        None,
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(tools.registry().names(), ["grep", "read"]);
    assert_eq!(
        tools
            .registry()
            .wire()
            .iter()
            .map(|spec| spec.name.as_str())
            .collect::<Vec<_>>(),
        ["grep", "read"]
    );
    assert!(matches!(
        assemble_session(
            registry,
            dependencies(&fixture.0, false, false),
            SessionOptions::default(),
            None,
            &cancel
        )
        .await,
        Err(SessionToolError::Registration(_))
    ));
    let frozen = Registry::new();
    frozen.wire();
    assert!(matches!(
        assemble_session(
            frozen,
            dependencies(&fixture.0, false, false),
            SessionOptions::default(),
            None,
            &cancel
        )
        .await,
        Err(SessionToolError::FrozenRegistry)
    ));
}

struct TestDirectory(std::path::PathBuf);
impl TestDirectory {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-registry-tools-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(arbitrate_core::paths::canonical_project_root(&path).unwrap())
    }
}
impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn worktree_names_require_trusted_registration_before_whitelisting() {
    use arbitrate_tools::{tools::worktree::EnterWorktree, worktree::Manager};

    let fixture = TestDirectory::new();
    let paths = Paths::from_root(fixture.0.join("home"));
    let manager = Arc::new(Manager::new(&paths, &fixture.0).unwrap());
    let (_source, cancel) = CancelSource::new();
    let options = || SessionOptions {
        whitelist: "enter_worktree",
        ..SessionOptions::default()
    };

    assert!(matches!(
        assemble_session(
            Registry::new(),
            dependencies(&fixture.0, false, false),
            options(),
            None,
            &cancel,
        ).await,
        Err(SessionToolError::UnknownTools { unknown, .. }) if unknown == ["enter_worktree"]
    ));
    let mut preinjected = Registry::new();
    preinjected
        .register(Arc::new(EnterWorktree::new(manager.clone())))
        .unwrap();
    assert!(matches!(
        apply_tools_whitelist(&mut preinjected, "enter_worktree"),
        Err(SessionToolError::UnknownTools { unknown, .. }) if unknown == ["enter_worktree"]
    ));
    let mut deps = dependencies(&fixture.0, false, false);
    deps.worktrees = Some(manager.clone());
    assert!(matches!(
        assemble_session(preinjected, deps, options(), None, &cancel).await,
        Err(SessionToolError::ReservedName(name)) if name == "enter_worktree"
    ));
    let mut deps = dependencies(&fixture.0, false, false);
    deps.worktrees = Some(manager);
    let tools = assemble_session(Registry::new(), deps, options(), None, &cancel)
        .await
        .unwrap();
    assert_eq!(tools.registry().names(), ["enter_worktree"]);
}
