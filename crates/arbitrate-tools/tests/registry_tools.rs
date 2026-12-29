use std::path::Path;
use std::sync::Arc;

use arbitrate_core::{agenttypes, paths::Paths};
use arbitrate_deepseek::Client;
use arbitrate_state::{memory::ProjectMemory, skill::SkillSet};
use arbitrate_tools::{
    askuser, bgjob,
    cancel::{CancelSource, ExecContext},
    lspclient,
    permission::{Policy, Preference, Workflow},
    registry::{Registry, assert_no_tool_streams_and_is_read_only},
    spawner::{AgentSpawner, SpawnFuture, SpawnRequest, SpawnResult, SpawnStatus, Templates},
    tools::{
        BuiltinDependencies, DeepSeekTools, DynamicSessionSlots, MemoryDependencies,
        SessionOptions, SessionToolError, apply_tools_whitelist, assemble_child, assemble_session,
        assemble_session_with_slots, bash, grep::Grep, listdir::ListDir, plan, propose,
        skillinstall,
    },
};

struct Sink;
impl propose::Sink for Sink {
    fn approved(&self, _: &[String], _: bool) {}
    fn adjust_requested(&self, _: &str) {}
    fn cancelled(&self) {}
}

struct Spawner;

impl AgentSpawner for Spawner {
    fn spawn(&self, _ctx: ExecContext, request: SpawnRequest) -> SpawnFuture<'_> {
        Box::pin(async move {
            Ok(SpawnResult {
                subagent_id: "fixture-sid".into(),
                status: SpawnStatus::Completed,
                output: request.prompt,
                diagnostics: Vec::new(),
            })
        })
    }
}

fn trusted_slots(spawner: Arc<dyn AgentSpawner>) -> DynamicSessionSlots {
    let mut set = agenttypes::Set::default();
    for definition in agenttypes::builtins() {
        set.add(definition);
    }
    DynamicSessionSlots {
        agent: Some((Templates::new(Arc::new(set)), spawner)),
        ..Default::default()
    }
}

fn names(values: &[&str]) -> Vec<String> {
    values.iter().map(|name| (*name).to_owned()).collect()
}

#[tokio::test]
async fn agent_is_a_saved_session_capability_and_cannot_expand_the_child_registry() {
    let fixture = TestDirectory::new();
    let (_, cancel) = CancelSource::new();
    let options = SessionOptions {
        whitelist: "agent",
        ..SessionOptions::default()
    };
    let parent = assemble_session_with_slots(
        Registry::new(),
        dependencies(&fixture.0, false, false),
        trusted_slots(Arc::new(Spawner)),
        options.clone(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    let ctx = ExecContext::new(Arc::new(Policy::new(&fixture.0, Preference::Deny).unwrap()));
    assert_eq!(parent.registry().names(), ["agent"]);
    assert_eq!(
        parent
            .registry()
            .dispatch(
                &ctx,
                "agent",
                r#"{
            "description":"Fixture","prompt":"run the task"
        }"#
            )
            .await
            .unwrap(),
        "run the task"
    );
    let child = assemble_child(
        &parent,
        &names(&["agent", "read", "ask_user"]),
        dependencies(&fixture.0, false, false),
        SessionOptions::default(),
        None,
    )
    .unwrap();
    assert!(child.registry().is_frozen());
    assert!(child.registry().is_empty());
    assert!(matches!(
        assemble_session_with_slots(
            Registry::new(),
            dependencies(&fixture.0, false, false),
            trusted_slots(Arc::new(Spawner)),
            SessionOptions { save: false, ..options },
            None,
            &cancel,
        ).await,
        Err(SessionToolError::UnknownTools { unknown, .. }) if unknown == ["agent"]
    ));
}

#[tokio::test]
async fn child_registry_preserves_parent_search_and_observe_on_other_lanes() {
    struct IgnoreCost;
    impl arbitrate_tools::callbacks::CostSink for IgnoreCost {
        fn record_flat_cost(&self, _: f64) {}
    }

    let fixture = TestDirectory::new();
    let (_, cancel) = CancelSource::new();
    let deps = dependencies(&fixture.0, true, true);
    let client = deps.deepseek.as_ref().unwrap().client.clone();
    let parent = assemble_session(
        Registry::new(),
        deps,
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    let allowed = names(&[
        "think",
        "fim_complete",
        "web_search",
        "memory_observe",
        "read",
        "read",
        "ask_user",
    ]);
    let child = assemble_child(
        &parent,
        &allowed,
        dependencies(&fixture.0, false, true),
        SessionOptions {
            auto_distill: false,
            ..Default::default()
        },
        Some((client, Arc::new(IgnoreCost))),
    )
    .unwrap();
    assert_eq!(
        child.registry().names(),
        ["memory_observe", "read", "web_search"]
    );
}

#[tokio::test]
async fn shutting_down_session_cancels_and_drains_its_active_spawner() {
    use std::time::Duration;
    use tokio::sync::Notify;

    #[derive(Default)]
    struct WaitForCancel {
        began: Notify,
        cancelled: Notify,
        finish: Notify,
    }
    impl AgentSpawner for WaitForCancel {
        fn spawn(&self, ctx: ExecContext, _request: SpawnRequest) -> SpawnFuture<'_> {
            Box::pin(async move {
                self.began.notify_one();
                ctx.cancelled().await;
                self.cancelled.notify_one();
                self.finish.notified().await;
                Ok(SpawnResult {
                    subagent_id: "fixture".into(),
                    status: SpawnStatus::Failed,
                    output: "settled".into(),
                    diagnostics: Vec::new(),
                })
            })
        }
    }

    let fixture = TestDirectory::new();
    let (_, cancel) = CancelSource::new();
    let spawner = Arc::new(WaitForCancel::default());
    let tools = Arc::new(
        assemble_session_with_slots(
            Registry::new(),
            dependencies(&fixture.0, false, false),
            trusted_slots(spawner.clone()),
            SessionOptions::default(),
            None,
            &cancel,
        )
        .await
        .unwrap(),
    );
    let ctx = ExecContext::new(Arc::new(Policy::new(&fixture.0, Preference::Deny).unwrap()));
    let dispatch = tokio::spawn({
        let tools = tools.clone();
        async move {
            tools
                .registry()
                .dispatch(
                    &ctx,
                    "agent",
                    r#"{
                "description":"Fixture","prompt":"wait for cancellation"
            }"#,
                )
                .await
        }
    });
    let deadline = Duration::from_secs(5);
    tokio::time::timeout(deadline, spawner.began.notified())
        .await
        .unwrap();
    let shutdown = tokio::spawn(async move { tools.shutdown().await });
    tokio::time::timeout(deadline, spawner.cancelled.notified())
        .await
        .unwrap();
    assert!(!shutdown.is_finished());
    spawner.finish.notify_one();
    assert_eq!(
        tokio::time::timeout(deadline, dispatch)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        "settled"
    );
    assert!(
        tokio::time::timeout(deadline, shutdown)
            .await
            .unwrap()
            .unwrap()
            .is_empty()
    );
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
    let tools = assemble_session_with_slots(
        Registry::new(),
        deps,
        DynamicSessionSlots {
            wakeup: Some(Arc::new(arbitrate_tools::routines::store::Store::new(
                fixture.0.join("cron/jobs.jsonl"),
            ))),
            ..trusted_slots(Arc::new(Spawner))
        },
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    let names = [
        "Skill",
        "agent",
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
        "schedule_wakeup",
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
                "agent"
                    | "git"
                    | "grep"
                    | "list_dir"
                    | "read"
                    | "references"
                    | "web_search"
                    | "webfetch"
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
async fn child_repeat_guard_and_observations_are_independent_of_parent() {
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
    let second = assemble_child(
        &first,
        &names(&["read", "write"]),
        dependencies(&fixture.0, false, false),
        SessionOptions::default(),
        None,
    )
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
    second
        .registry()
        .dispatch(&ctx, "write", write)
        .await
        .unwrap();
    policy.set_workflow(Workflow::PlanAnalyze);
    let denied = first
        .registry()
        .dispatch(&ctx, "write", write)
        .await
        .unwrap_err();
    assert!(denied.is_denied());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "different");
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

#[tokio::test]
async fn preinjected_agent_tool_is_rejected_as_reserved_name() {
    use arbitrate_tools::tools::agent::AgentTool;

    let fixture = TestDirectory::new();
    let (_source, cancel) = CancelSource::new();
    let mut set = agenttypes::Set::default();
    for def in agenttypes::builtins() {
        set.add(def);
    }
    let agent_tool = Arc::new(AgentTool::new(
        Templates::new(Arc::new(set)),
        Arc::new(Spawner),
    ));

    let mut preinjected = Registry::new();
    preinjected.register(agent_tool.clone()).unwrap();
    assert!(matches!(
        assemble_session_with_slots(
            preinjected,
            dependencies(&fixture.0, false, false),
            trusted_slots(Arc::new(Spawner)),
            SessionOptions::default(),
            None,
            &cancel,
        )
        .await,
        Err(SessionToolError::ReservedName(name)) if name == "agent"
    ));

    let mut preinjected_plain = Registry::new();
    preinjected_plain.register(agent_tool).unwrap();
    assert!(matches!(
        assemble_session(
            preinjected_plain,
            dependencies(&fixture.0, false, false),
            SessionOptions::default(),
            None,
            &cancel,
        )
        .await,
        Err(SessionToolError::ReservedName(name)) if name == "agent"
    ));
}

#[tokio::test]
async fn sibling_child_sessions_have_independent_repeat_guards_and_observation_stores() {
    let fixture = TestDirectory::new();
    let file_a = fixture.0.join("a.txt");
    let file_b = fixture.0.join("b.txt");
    std::fs::write(&file_a, "alpha\n").unwrap();
    std::fs::write(&file_b, "beta\n").unwrap();
    let (_source, cancel) = CancelSource::new();

    let parent = assemble_session(
        Registry::new(),
        dependencies(&fixture.0, false, false),
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    let allowed = names(&["read", "write"]);
    let child_a = assemble_child(
        &parent,
        &allowed,
        dependencies(&fixture.0, false, false),
        SessionOptions::default(),
        None,
    )
    .unwrap();
    let child_b = assemble_child(
        &parent,
        &allowed,
        dependencies(&fixture.0, false, false),
        SessionOptions::default(),
        None,
    )
    .unwrap();

    let policy = Arc::new(Policy::new(&fixture.0, Preference::Deny).unwrap());
    let ctx = ExecContext::new(policy);

    let read_a = r#"{"path":"a.txt"}"#;
    let read_b = r#"{"path":"b.txt"}"#;
    let write_a = r#"{"path":"a.txt","content":"alpha-updated\n"}"#;
    let write_b = r#"{"path":"b.txt","content":"beta-updated\n"}"#;

    for i in 1..=3 {
        let out = child_a
            .registry()
            .dispatch(&ctx, "read", read_a)
            .await
            .unwrap();
        assert_eq!(out.contains("[repeat-guard]"), i == 3, "child_a call #{i}");
    }

    assert!(
        child_b
            .registry()
            .dispatch(&ctx, "write", write_a)
            .await
            .is_err()
    );
    child_a
        .registry()
        .dispatch(&ctx, "write", write_a)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&file_a).unwrap(), "alpha-updated\n");

    let first_b_read_a = child_b
        .registry()
        .dispatch(&ctx, "read", read_a)
        .await
        .unwrap();
    assert!(!first_b_read_a.contains("[repeat-guard]"));

    let first_b_read_b = child_b
        .registry()
        .dispatch(&ctx, "read", read_b)
        .await
        .unwrap();
    assert!(!first_b_read_b.contains("[repeat-guard]"));
    assert!(
        child_a
            .registry()
            .dispatch(&ctx, "write", write_b)
            .await
            .is_err()
    );
    child_b
        .registry()
        .dispatch(&ctx, "write", write_b)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&file_b).unwrap(), "beta-updated\n");

    for i in 2..=3 {
        let out = child_b
            .registry()
            .dispatch(&ctx, "read", read_b)
            .await
            .unwrap();
        assert_eq!(out.contains("[repeat-guard]"), i == 3, "child_b call #{i}");
    }
    let fourth_a_read_a = child_a
        .registry()
        .dispatch(&ctx, "read", read_a)
        .await
        .unwrap();
    assert!(!fourth_a_read_a.contains("[repeat-guard]"));
}

#[tokio::test]
async fn preinjected_wakeup_cannot_satisfy_the_host_slot_or_whitelist() {
    use arbitrate_tools::{routines::store::Store, tools::wakeup::WakeupTool};

    let fixture = TestDirectory::new();
    let (_source, cancel) = CancelSource::new();
    let store = Arc::new(Store::new(fixture.0.join("cron/jobs.jsonl")));
    let mut registry = Registry::new();
    registry
        .register(Arc::new(WakeupTool::new(store.clone())))
        .unwrap();
    assert!(matches!(
        apply_tools_whitelist(&mut registry, "schedule_wakeup"),
        Err(SessionToolError::UnknownTools { unknown, .. }) if unknown == ["schedule_wakeup"]
    ));
    assert!(matches!(
        assemble_session_with_slots(
            registry,
            dependencies(&fixture.0, false, false),
            DynamicSessionSlots {
                wakeup: Some(store),
                ..Default::default()
            },
            SessionOptions::default(),
            None,
            &cancel,
        )
        .await,
        Err(SessionToolError::ReservedName(name)) if name == "schedule_wakeup"
    ));
}
