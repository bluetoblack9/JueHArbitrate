use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use arbitrate_core::{
    agenttypes::{self, Definition, LoadOptions, Origin, Set, builtins},
    pricing::{MODEL_GLM_53, MODEL_OPENCODE_V41_FLASH, MODEL_V41_FLASH},
};
use arbitrate_tools::{
    cancel::ExecContext,
    permission::{Policy, Preference, Workflow},
    registry::{PlanAnalyzeDecision, Registry, Tool, ToolError},
    spawner::{
        AgentSpawner, Isolation, ResolveError, RouteProvider, SpawnFuture, SpawnRequest,
        SpawnResult, SpawnStatus, Templates, format_background_done, format_background_failed,
        format_background_lost, format_background_resumed, format_background_started,
        format_completed, format_continued, format_failed,
    },
    tools::agent::AgentTool,
};
use serde_json::{Value, json};

#[derive(Default)]
struct Spawns(Mutex<Vec<SpawnRequest>>);

impl AgentSpawner for Spawns {
    fn spawn(&self, _ctx: ExecContext, request: SpawnRequest) -> SpawnFuture<'_> {
        self.0.lock().unwrap().push(request);
        Box::pin(async {
            Ok(SpawnResult {
                subagent_id: "test-sub-abc".into(),
                status: SpawnStatus::Completed,
                output: "[agent: completed] done".into(),
                diagnostics: vec!["internal diagnostic".into()],
            })
        })
    }
}

fn templates(definitions: impl IntoIterator<Item = Definition>) -> Templates {
    let mut set = Set::default();
    for def in definitions.into_iter().chain(builtins()) {
        set.add(def);
    }
    Templates::new(Arc::new(set))
}

fn ctx(workflow: Workflow) -> ExecContext {
    let policy = Arc::new(Policy::new(".", Preference::Yolo).unwrap());
    policy.set_workflow(workflow);
    ExecContext::new(policy)
}

fn request(agent_type: &str) -> SpawnRequest {
    SpawnRequest {
        description: "Check project".into(),
        prompt: "Inspect behavior".into(),
        agent_type: agent_type.into(),
        provider: String::new(),
        model: String::new(),
        isolation: Isolation::None,
        parent_turn: 0,
        background: false,
        session_id: String::new(),
    }
}

#[test]
fn instances_freeze_distinct_schema_bytes_and_truncate_description_by_scalar() {
    let custom = Definition {
        name: "custom".into(),
        description: format!("\"{}tail", "中".repeat(199)),
        body: "role".into(),
        origin: Origin::Project,
        ..Default::default()
    };
    let spawner = Arc::new(Spawns::default());
    let one = AgentTool::new(templates([custom.clone()]), spawner.clone());
    let other = AgentTool::new(templates([]), spawner.clone());
    let repeated = AgentTool::new(templates([custom]), spawner);
    assert_eq!(one.schema_json(), repeated.schema_json());
    assert_ne!(one.schema_json(), other.schema_json());
    assert!(
        one.description()
            .ends_with("custom, general-purpose, explore, plan.")
    );
    let spec: Value = serde_json::from_str(one.schema_json()).unwrap();
    let ty = &spec["properties"]["subagent_type"];
    assert_eq!(
        ty["enum"],
        json!(["custom", "general-purpose", "explore", "plan"])
    );
    assert!(
        ty["description"]
            .as_str()
            .unwrap()
            .starts_with(&format!("custom: \"{}… general-purpose:", "中".repeat(199)))
    );
    assert_eq!(spec["required"], json!(["description", "prompt"]));
    assert_eq!(spec["additionalProperties"], false);
    assert_eq!(spec["properties"].as_object().unwrap().len(), 8);
    assert_eq!(spec["properties"]["run_in_background"]["type"], "boolean");
    assert_eq!(spec["properties"]["session_id"]["type"], "string");
    assert!(one.is_read_only());
    assert!(!one.supports_streaming());
}

#[tokio::test]
async fn agent_validates_before_spawning_and_only_returns_the_wire_result() {
    let spawns = Arc::new(Spawns::default());
    let tool = AgentTool::new(templates([]), spawns.clone());
    let ctx = ctx(Workflow::None);
    for unsupported in ["unknown_flag", "max_turns"] {
        let mut args = json!({"description": "work", "prompt": "inspect", "isolation": "worktree"});
        args[unsupported] = json!("unexpected");
        assert!(tool.execute(&ctx, &args.to_string()).await.is_err());
    }
    assert!(
        tool.execute(&ctx, r#"{"description":"work"}"#)
            .await
            .is_err()
    );
    let long = json!({
        "description": "work",
        "prompt": "a".repeat(32 * 1024 + 1),
        "isolation": "unknown"
    });
    assert_eq!(
        tool.execute(&ctx, &long.to_string()).await.unwrap(),
        "[agent: failed reason=prompt_too_long] prompt exceeds 32 KB; split the task into smaller subagent calls\n\n— sub-sid: "
    );
    assert!(spawns.0.lock().unwrap().is_empty());
    let args = json!({"description": "中".repeat(41), "prompt": "a".repeat(32 * 1024)});
    assert_eq!(
        tool.execute(&ctx, &args.to_string()).await.unwrap(),
        "[agent: completed] done"
    );
    let calls = spawns.0.lock().unwrap();
    assert_eq!(calls[0].agent_type, "general-purpose");
    assert_eq!(calls[0].isolation, Isolation::None);
    assert_eq!(
        calls[0].description,
        format!("{}…(truncated)", "中".repeat(40))
    );
}

#[tokio::test]
async fn analyze_checks_the_winning_definition_and_rejects_isolation_before_spawn() {
    let spawner = Arc::new(Spawns::default());
    let definitions = templates([Definition {
        name: "explore".into(),
        description: "Overridden".into(),
        body: "No analysis restriction".into(),
        origin: Origin::Project,
        ..Default::default()
    }]);
    let tool = Arc::new(AgentTool::new(definitions, spawner.clone()));
    let mut registry = Registry::new();
    registry.register(tool.clone()).unwrap();
    let ctx = ctx(Workflow::PlanAnalyze);
    for (agent_type, isolation) in [("explore", "none"), ("plan", "worktree")] {
        let raw = json!({
            "description": "Check", "prompt": "Inspect", "subagent_type": agent_type,
            "isolation": isolation
        })
        .to_string();
        assert!(tool.execute(&ctx, &raw).await.unwrap_err().is_denied());
        assert!(
            registry
                .dispatch(&ctx, "agent", &raw)
                .await
                .unwrap_err()
                .is_denied()
        );
    }
    assert!(spawner.0.lock().unwrap().is_empty());
    assert!(
        registry
            .dispatch(
                &ctx,
                "agent",
                r#"{
        "description":"Check","prompt":"Inspect","subagent_type":"plan"
    }"#
            )
            .await
            .is_ok()
    );
}

#[test]
fn unknown_file_tools_fall_back_to_parent_subset_without_losing_restriction_or_route() {
    let definitions = templates([Definition {
        name: "review".into(),
        description: "Review".into(),
        workflow: "plan-analyze".into(),
        tools: vec!["z-typo".into(), "read".into(), "a-typo".into()],
        provider: "glm".into(),
        body: "Review the work".into(),
        origin: Origin::Project,
        ..Default::default()
    }]);
    let parent = ["read", "agent", "grep", "ask_user"].map(str::to_owned);
    let warnings = definitions.warnings(&parent);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("a-typo, z-typo"));
    let resolved = definitions
        .resolve(&ctx(Workflow::None), &request("review"), &parent)
        .unwrap();
    assert_eq!(resolved.body, "Review the work");
    assert_eq!(resolved.restriction.workflow, Some(Workflow::PlanAnalyze));
    assert_eq!(resolved.tool_names, ["grep", "read"]);
    let route = resolved.route.unwrap();
    assert_eq!(
        (route.provider, route.model),
        (RouteProvider::Glm, "glm-5.3")
    );
    let general = definitions
        .resolve(&ctx(Workflow::None), &request(""), &["agent".into()])
        .unwrap();
    assert!(general.tool_names.is_empty());
}

#[test]
fn invalid_definition_route_is_rejected_before_complete_call_override() {
    for origin in [Origin::Project, Origin::Config] {
        let definitions = templates([Definition {
            name: "explore".into(),
            description: "Overridden".into(),
            body: "Inspect".into(),
            provider: "glm".into(),
            model: "deepseek-flash".into(),
            origin,
            ..Default::default()
        }]);
        let mut req = request("explore");
        req.provider = "opencode".into();
        req.model = "deepseek-v4.1-flash".into();
        assert!(matches!(
            definitions.resolve(&ctx(Workflow::None), &req, &[]),
            Err(ResolveError::Failure {
                reason: "spawn_error",
                ..
            })
        ));
        assert_eq!(definitions.warnings(&[]).len(), 1);
    }
}

#[test]
fn call_route_overrides_each_field_before_inference() {
    let definitions = templates([Definition {
        name: "review".into(),
        description: "Review".into(),
        body: "Inspect".into(),
        provider: "glm".into(),
        model: "glm-5.3".into(),
        origin: Origin::Project,
        ..Default::default()
    }]);
    let ctx = ctx(Workflow::None);
    let mut req = request("review");
    req.provider = "deepseek".into();
    assert!(matches!(
        definitions.resolve(&ctx, &req, &[]),
        Err(ResolveError::Failure {
            reason: "spawn_error",
            ..
        })
    ));
    req.model = "deepseek-flash".into();
    let route = definitions.resolve(&ctx, &req, &[]).unwrap().route.unwrap();
    assert_eq!(
        (route.provider, route.model),
        (RouteProvider::DeepSeek, "deepseek-flash")
    );
    let mut req = request("general-purpose");
    assert!(
        definitions
            .resolve(&ctx, &req, &[])
            .unwrap()
            .route
            .is_none()
    );
    req.model = "deepseek-v4.1-flash".into();
    let route = definitions.resolve(&ctx, &req, &[]).unwrap().route.unwrap();
    assert_eq!(
        (route.provider, route.model),
        (RouteProvider::OpenCode, "deepseek-v4.1-flash")
    );
}

#[test]
fn summary_keeps_utf8_boundaries_and_failure_footer_even_without_a_sid() {
    let summary = format!("  {}\n{}", "é".repeat(61), "中".repeat(2000));
    let result = format_completed("child-abc", &summary, 2, 29);
    let expected_body = format!("  {}\n{}", "é".repeat(61), "中".repeat(1323));
    assert_eq!(
        result,
        format!(
            "[agent: completed] {}\n\n{expected_body}\n…(truncated)\n\n— sub-sid: abc · turns: 2 · tokens: 29",
            "é".repeat(60)
        )
    );
    assert_eq!(
        format_failed("", "spawn_error", ""),
        "[agent: failed reason=spawn_error]\n\n— sub-sid: "
    );
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-agent-tool-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn agent_rejects_invalid_isolation_and_strict_argument_cases_before_spawning() {
    let spawns = Arc::new(Spawns::default());
    let tool = AgentTool::new(templates([]), spawns.clone());
    let ctx = ctx(Workflow::None);

    let invalid_isolation = json!({
        "description": "work",
        "prompt": "inspect the repo",
        "isolation": "sandbox"
    });
    assert_eq!(
        tool.execute(&ctx, &invalid_isolation.to_string())
            .await
            .unwrap(),
        "[agent: failed reason=spawn_error] isolation must be one of: none, worktree (got sandbox)\n\n— sub-sid: "
    );

    for bad_args in [
        json!({"prompt": "inspect"}),
        json!({"description": "", "prompt": "inspect"}),
        json!({"description": "work", "prompt": ""}),
        json!({"session_id": "20261224-000000-0123456789abcdef", "prompt": ""}),
        json!({"description": "work", "prompt": "inspect", "unexpected_extra": true}),
    ] {
        let err = tool.execute(&ctx, &bad_args.to_string()).await.unwrap_err();
        assert!(
            matches!(err, ToolError::InvalidArgs(_)),
            "expected InvalidArgs for {bad_args}: {err}"
        );
    }

    let bg_wt = json!({
        "description": "work",
        "prompt": "inspect",
        "isolation": "worktree",
        "run_in_background": true
    });
    let bg_wt_out = tool.execute(&ctx, &bg_wt.to_string()).await.unwrap();
    assert!(
        bg_wt_out.starts_with("[agent: failed reason=spawn_error]"),
        "{bg_wt_out}"
    );
    assert!(bg_wt_out.contains("run_in_background"), "{bg_wt_out}");

    assert!(spawns.0.lock().unwrap().is_empty());
}

#[test]
fn agent_schema_truncates_type_description_at_200_scalars_excluding_type_name() {
    let exact_name = "long-type-name-exact-two-hundred-scalars-do-not-truncate";
    let over_name = "long-type-name-over-two-hundred-scalars-must-truncate-here";
    let exact_desc = "中".repeat(200);
    let over_desc = format!("{}x", "中".repeat(200));

    let tool = AgentTool::new(
        templates([
            Definition {
                name: exact_name.into(),
                description: exact_desc.clone(),
                body: "role".into(),
                origin: Origin::Project,
                ..Default::default()
            },
            Definition {
                name: over_name.into(),
                description: over_desc,
                body: "role".into(),
                origin: Origin::Project,
                ..Default::default()
            },
        ]),
        Arc::new(Spawns::default()),
    );

    let spec: Value = serde_json::from_str(tool.schema_json()).unwrap();
    let desc = spec["properties"]["subagent_type"]["description"]
        .as_str()
        .unwrap();

    assert!(desc.contains(&format!("{exact_name}: {exact_desc} ")));
    assert!(!desc.contains(&format!("{exact_name}: {exact_desc}…")));
    assert!(desc.contains(&format!("{over_name}: {}… ", "中".repeat(200))));
    assert!(!desc.contains(&format!("{over_name}: {}x", "中".repeat(200))));
}

#[tokio::test]
async fn agent_truncates_call_description_at_120_bytes_preserving_utf8_boundaries() {
    let spawns = Arc::new(Spawns::default());
    let tool = AgentTool::new(templates([]), spawns.clone());
    let ctx = ctx(Workflow::None);

    let exact_multibyte = "中".repeat(40);
    assert_eq!(exact_multibyte.len(), 120);
    let exact_ascii = "a".repeat(120);
    let over_ascii = "a".repeat(121);
    let crossing_multibyte = format!("a{}", "中".repeat(40));
    assert_eq!(crossing_multibyte.len(), 121);

    for description in [
        exact_multibyte.clone(),
        exact_ascii.clone(),
        over_ascii,
        crossing_multibyte,
    ] {
        let raw = json!({"description": description, "prompt": "inspect"}).to_string();
        assert_eq!(
            tool.execute(&ctx, &raw).await.unwrap(),
            "[agent: completed] done"
        );
    }

    let calls = spawns.0.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].description, exact_multibyte);
    assert_eq!(calls[1].description, exact_ascii);
    assert_eq!(
        calls[2].description,
        format!("{}…(truncated)", "a".repeat(120))
    );
    assert_eq!(
        calls[3].description,
        format!("a{}…(truncated)", "中".repeat(39))
    );
}

#[test]
fn agent_tool_freezes_disk_definitions_across_session_edits_and_matches_across_loads() {
    let dir = TempDir::new("freeze");
    let agents_dir = dir.0.join(".arbitrate").join("agents");
    fs::create_dir_all(&agents_dir).unwrap();
    let review_md = agents_dir.join("review.md");
    fs::write(
        &review_md,
        "---\ndescription: First disk version\n---\nInitial body\n",
    )
    .unwrap();

    let load_opts = || LoadOptions {
        project_dir: Some(dir.0.clone()),
        user_agents_dir: Some(dir.0.join("missing-user-agents")),
        config_agents: BTreeMap::new(),
    };
    let spawner = Arc::new(Spawns::default());
    let (set1, stats1) = agenttypes::load(&load_opts());
    let (set2, stats2) = agenttypes::load(&load_opts());
    assert!(stats1.errors.is_empty(), "{:?}", stats1.errors);
    assert!(stats2.errors.is_empty(), "{:?}", stats2.errors);

    let first = AgentTool::new(Templates::new(Arc::new(set1)), spawner.clone());
    let second = AgentTool::new(Templates::new(Arc::new(set2)), spawner.clone());
    assert_eq!(first.schema_json(), second.schema_json());
    assert_eq!(first.description(), second.description());

    let frozen_schema = first.schema_json().to_owned();
    let frozen_desc = first.description().to_owned();

    fs::write(
        &review_md,
        "---\ndescription: Mutated disk version\n---\nUpdated body\n",
    )
    .unwrap();
    fs::write(
        agents_dir.join("extra.md"),
        "---\ndescription: Added mid-session\n---\nExtra body\n",
    )
    .unwrap();

    assert_eq!(first.schema_json(), frozen_schema);
    assert_eq!(first.description(), frozen_desc);

    let (set_after, stats_after) = agenttypes::load(&load_opts());
    assert!(stats_after.errors.is_empty(), "{:?}", stats_after.errors);
    let reloaded = AgentTool::new(Templates::new(Arc::new(set_after)), spawner);
    assert_ne!(reloaded.schema_json(), frozen_schema);
    assert_ne!(reloaded.description(), frozen_desc);
}

#[test]
fn format_completed_failed_and_short_sid_boundaries() {
    let leading_blank = "\n   \n\t\n  First headline  \nSecond line";
    assert_eq!(
        format_completed("plain", leading_blank, 1, 10),
        format!(
            "[agent: completed] First headline\n\n{leading_blank}\n\n— sub-sid: plain · turns: 1 · tokens: 10"
        )
    );

    let exact_headline = "中".repeat(40);
    assert_eq!(exact_headline.len(), 120);
    assert_eq!(
        format_completed("prefix-", &exact_headline, 1, 0),
        format!(
            "[agent: completed] {exact_headline}\n\n{exact_headline}\n\n— sub-sid: prefix- · turns: 1 · tokens: 0"
        )
    );

    let crossing_headline = format!("a{}", "中".repeat(40));
    assert_eq!(crossing_headline.len(), 121);
    assert_eq!(
        format_completed(
            "20261224-010203-0123456789abcdef",
            &crossing_headline,
            3,
            42
        ),
        format!(
            "[agent: completed] a{}\n\n{crossing_headline}\n\n— sub-sid: 0123456789abcdef · turns: 3 · tokens: 42",
            "中".repeat(39)
        )
    );

    let exact_body = "a".repeat(4096);
    assert_eq!(
        format_completed("sid-1", &exact_body, 1, 5),
        format!(
            "[agent: completed] {}\n\n{exact_body}\n\n— sub-sid: 1 · turns: 1 · tokens: 5",
            "a".repeat(120)
        )
    );

    let over_body = "a".repeat(4097);
    assert_eq!(
        format_completed("sid-2", &over_body, 1, 5),
        format!(
            "[agent: completed] {}\n\n{}\n…(truncated)\n\n— sub-sid: 2 · turns: 1 · tokens: 5",
            "a".repeat(120),
            "a".repeat(4096)
        )
    );

    let crossing_body = format!("aa{}", "中".repeat(1365));
    assert_eq!(crossing_body.len(), 4097);
    assert_eq!(
        format_completed("sid-3", &crossing_body, 1, 5),
        format!(
            "[agent: completed] aa{}\n\naa{}\n…(truncated)\n\n— sub-sid: 3 · turns: 1 · tokens: 5",
            "中".repeat(39),
            "中".repeat(1364)
        )
    );

    assert_eq!(
        format_failed("20261224-010203-deadbeef", "spawn_error", "bad route"),
        "[agent: failed reason=spawn_error] bad route\n\n— sub-sid: deadbeef"
    );
    assert_eq!(
        format_failed("sub-123", "cancelled", ""),
        "[agent: failed reason=cancelled]\n\n— sub-sid: 123"
    );
    assert_eq!(
        format_failed("single", "timeout", "stopped"),
        "[agent: failed reason=timeout] stopped\n\n— sub-sid: single"
    );
    assert_eq!(
        format_failed("trailing-", "timeout", ""),
        "[agent: failed reason=timeout]\n\n— sub-sid: trailing-"
    );
}

#[test]
fn templates_enforce_builtin_intersection_override_isolation_and_custom_inheritance() {
    let parent = ["read", "write", "bash", "agent", "ask_user"].map(str::to_owned);
    let builtin_templates = templates([]);
    assert!(builtin_templates.warnings(&parent).is_empty());
    for ty in ["explore", "plan"] {
        let resolved = builtin_templates
            .resolve(&ctx(Workflow::None), &request(ty), &parent)
            .unwrap();
        assert_eq!(resolved.tool_names, ["read"]);
        assert_eq!(resolved.restriction.workflow, Some(Workflow::PlanAnalyze));
    }

    let dir = TempDir::new("config-clones");
    let (config_set, stats) = agenttypes::load(&LoadOptions {
        project_dir: Some(dir.0.clone()),
        user_agents_dir: Some(dir.0.join("missing-user")),
        config_agents: BTreeMap::from([
            (
                "explore".into(),
                agenttypes::RouteOverride {
                    provider: "glm".into(),
                    ..Default::default()
                },
            ),
            (
                "plan".into(),
                agenttypes::RouteOverride {
                    provider: "opencode".into(),
                    ..Default::default()
                },
            ),
        ]),
    });
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    let config_templates = Templates::new(Arc::new(config_set));
    assert!(config_templates.warnings(&parent).is_empty());
    for ty in ["explore", "plan"] {
        assert_eq!(
            config_templates.definitions().get(ty).unwrap().origin,
            Origin::Config
        );
        let resolved = config_templates
            .resolve(&ctx(Workflow::None), &request(ty), &parent)
            .unwrap();
        assert_eq!(resolved.tool_names, ["read"]);
        assert_eq!(resolved.restriction.workflow, Some(Workflow::PlanAnalyze));
    }

    let overridden_explore = templates([
        Definition {
            name: "explore".into(),
            description: "File override without plan-analyze".into(),
            tools: vec!["write".into()],
            body: "Unrestricted custom explore".into(),
            origin: Origin::Project,
            ..Default::default()
        },
        Definition {
            name: "helper".into(),
            description: "Inherits parent minus excluded".into(),
            body: "Help out".into(),
            origin: Origin::Project,
            ..Default::default()
        },
    ]);
    assert!(overridden_explore.warnings(&parent).is_empty());
    let resolved_explore = overridden_explore
        .resolve(&ctx(Workflow::None), &request("explore"), &parent)
        .unwrap();
    assert_eq!(resolved_explore.restriction.workflow, None);
    assert_eq!(resolved_explore.tool_names, ["write"]);

    let resolved_helper = overridden_explore
        .resolve(&ctx(Workflow::None), &request("helper"), &parent)
        .unwrap();
    assert_eq!(resolved_helper.tool_names, ["bash", "read", "write"]);

    assert!(matches!(
        overridden_explore.resolve(&ctx(Workflow::None), &request("missing-type"), &parent),
        Err(ResolveError::Failure {
            reason: "spawn_error",
            ..
        })
    ));

    for bad in [
        Definition {
            name: "bad-workflow".into(),
            description: "Invalid workflow".into(),
            workflow: "plan-execute".into(),
            body: "Role".into(),
            origin: Origin::Project,
            ..Default::default()
        },
        Definition {
            name: "bad-agent-tool".into(),
            description: "Forbidden agent".into(),
            tools: vec!["agent".into()],
            body: "Role".into(),
            origin: Origin::Project,
            ..Default::default()
        },
        Definition {
            name: "bad-ask-tool".into(),
            description: "Forbidden ask_user".into(),
            tools: vec!["ask_user".into()],
            body: "Role".into(),
            origin: Origin::Project,
            ..Default::default()
        },
        Definition {
            name: "general-purpose".into(),
            description: "File override empty body".into(),
            body: "   \n  ".into(),
            origin: Origin::Project,
            ..Default::default()
        },
        Definition {
            name: "empty-custom".into(),
            description: "Custom empty body".into(),
            body: "\t\n".into(),
            origin: Origin::User,
            ..Default::default()
        },
    ] {
        let name = bad.name.clone();
        let invalid = templates([bad]);
        assert!(!invalid.warnings(&parent).is_empty(), "{name}");
        assert!(
            matches!(
                invalid.resolve(&ctx(Workflow::None), &request(&name), &parent),
                Err(ResolveError::Failure {
                    reason: "spawn_error",
                    ..
                })
            ),
            "{name}"
        );
    }
}

#[test]
fn routing_matrix_covers_unknowns_all_three_lanes_and_cross_lane_conflicts() {
    let definitions = templates([Definition {
        name: "glm-only".into(),
        description: "GLM typed agent".into(),
        provider: "glm".into(),
        body: "Use GLM".into(),
        origin: Origin::Project,
        ..Default::default()
    }]);
    let ctx = ctx(Workflow::None);

    for bad_provider in ["anthropic", "unknown"] {
        let mut req = request("general-purpose");
        req.provider = bad_provider.into();
        assert!(matches!(
            definitions.resolve(&ctx, &req, &[]),
            Err(ResolveError::Failure {
                reason: "spawn_error",
                ..
            })
        ));
    }

    for bad_model in ["gpt-4o", "unknown-model"] {
        let mut req = request("general-purpose");
        req.model = bad_model.into();
        assert!(matches!(
            definitions.resolve(&ctx, &req, &[]),
            Err(ResolveError::Failure {
                reason: "spawn_error",
                ..
            })
        ));
    }

    for (provider, expected_provider, expected_model) in [
        ("deepseek", RouteProvider::DeepSeek, MODEL_V41_FLASH),
        ("glm", RouteProvider::Glm, MODEL_GLM_53),
        (
            "opencode",
            RouteProvider::OpenCode,
            MODEL_OPENCODE_V41_FLASH,
        ),
    ] {
        let mut req = request("general-purpose");
        req.provider = provider.into();
        let route = definitions.resolve(&ctx, &req, &[]).unwrap().route.unwrap();
        assert_eq!(
            (route.provider, route.model),
            (expected_provider, expected_model)
        );
    }

    for (model, expected_provider) in [
        (MODEL_V41_FLASH, RouteProvider::DeepSeek),
        (MODEL_GLM_53, RouteProvider::Glm),
        (MODEL_OPENCODE_V41_FLASH, RouteProvider::OpenCode),
    ] {
        let mut req = request("general-purpose");
        req.model = model.into();
        let route = definitions.resolve(&ctx, &req, &[]).unwrap().route.unwrap();
        assert_eq!((route.provider, route.model), (expected_provider, model));
    }

    let mut conflict = request("glm-only");
    conflict.model = MODEL_V41_FLASH.into();
    assert!(matches!(
        definitions.resolve(&ctx, &conflict, &[]),
        Err(ResolveError::Failure {
            reason: "spawn_error",
            ..
        })
    ));
}

#[tokio::test]
async fn continuation_defaults_description_truncates_utf8_and_requires_prompt() {
    let spawns = Arc::new(Spawns::default());
    let tool = AgentTool::new(templates([]), spawns.clone());
    let ctx = ctx(Workflow::None);

    // 1. Omitting description defaults to "continue <session_id>"
    let sid = "20261224-000000-0123456789abcdef";
    let raw = json!({
        "session_id": sid,
        "prompt": "follow up with tests"
    })
    .to_string();
    assert_eq!(
        tool.execute(&ctx, &raw).await.unwrap(),
        "[agent: completed] done"
    );

    // 2. Omitting description with long multi-byte session_id truncates at 120 UTF-8 bytes
    let long_sid = "中".repeat(40); // 120 bytes; "continue " + 120 = 129 bytes
    let raw_long = json!({
        "session_id": long_sid,
        "prompt": "follow up"
    })
    .to_string();
    assert_eq!(
        tool.execute(&ctx, &raw_long).await.unwrap(),
        "[agent: completed] done"
    );

    // 3. Missing prompt on continuation returns InvalidArgs and does not spawn
    for bad in [
        json!({"session_id": sid}),
        json!({"session_id": sid, "description": "explicit", "prompt": ""}),
    ] {
        let err = tool.execute(&ctx, &bad.to_string()).await.unwrap_err();
        assert!(
            matches!(err, ToolError::InvalidArgs(_)),
            "expected InvalidArgs for {bad}: {err}"
        );
    }

    let calls = spawns.0.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].session_id, sid);
    assert_eq!(calls[0].description, format!("continue {sid}"));
    assert_eq!(calls[1].session_id, long_sid);
    // "continue " is 9 bytes; 120 - 9 = 111 bytes = 37 * 3 bytes ("中".repeat(37))
    assert_eq!(
        calls[1].description,
        format!("continue {}…(truncated)", "中".repeat(37))
    );
}

#[tokio::test]
async fn background_with_worktree_rejected_before_spawn_in_none_and_denied_in_plan_analyze() {
    let spawner = Arc::new(Spawns::default());
    let tool = Arc::new(AgentTool::new(templates([]), spawner.clone()));
    let mut registry = Registry::new();
    registry.register(tool.clone()).unwrap();

    let fresh_bg_wt = json!({
        "description": "bg worktree",
        "prompt": "inspect",
        "subagent_type": "plan",
        "run_in_background": true,
        "isolation": "worktree"
    })
    .to_string();
    let cont_bg_wt = json!({
        "session_id": "20261224-000000-0123456789abcdef",
        "prompt": "continue in worktree",
        "run_in_background": true,
        "isolation": "worktree"
    })
    .to_string();

    // Workflow::None -> [agent: failed reason=spawn_error] for both fresh and continuation
    let ctx_none = ctx(Workflow::None);
    for raw in [&fresh_bg_wt, &cont_bg_wt] {
        let direct = tool.execute(&ctx_none, raw).await.unwrap();
        assert!(
            direct.starts_with("[agent: failed reason=spawn_error]"),
            "{direct}"
        );
        let dispatched = registry.dispatch(&ctx_none, "agent", raw).await.unwrap();
        assert_eq!(dispatched, direct);
    }

    // Workflow::PlanAnalyze -> PermissionDenied on both Registry::dispatch and direct execute
    let ctx_plan = ctx(Workflow::PlanAnalyze);
    for raw in [&fresh_bg_wt, &cont_bg_wt] {
        assert!(matches!(
            tool.plan_analyze_check(raw),
            PlanAnalyzeDecision::Deny { .. }
        ));
        assert!(tool.execute(&ctx_plan, raw).await.unwrap_err().is_denied());
        assert!(
            registry
                .dispatch(&ctx_plan, "agent", raw)
                .await
                .unwrap_err()
                .is_denied()
        );
    }

    assert!(spawner.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn plan_analyze_continuation_delegates_and_skips_default_template_validation() {
    let spawner = Arc::new(Spawns::default());
    // Override general-purpose with a conflicting route (provider=glm + model=deepseek-flash)
    // and add a non-plan-analyze custom agent type.
    let definitions = templates([
        Definition {
            name: "general-purpose".into(),
            description: "Conflicting route override".into(),
            provider: "glm".into(),
            model: MODEL_V41_FLASH.into(),
            origin: Origin::Config,
            ..Default::default()
        },
        Definition {
            name: "write-agent".into(),
            description: "Write-capable agent".into(),
            body: "Edit files".into(),
            origin: Origin::Project,
            ..Default::default()
        },
    ]);
    let tool = Arc::new(AgentTool::new(definitions, spawner.clone()));
    let mut registry = Registry::new();
    registry.register(tool.clone()).unwrap();
    let ctx_plan = ctx(Workflow::PlanAnalyze);

    let sid = "20261224-000000-0123456789abcdef";
    let cases = [
        // Omitted subagent_type defaults to general-purpose (which has conflicting route & no plan-analyze)
        json!({
            "session_id": sid,
            "prompt": "continue analysis"
        }),
        // Caller-passed non-plan-analyze subagent_type is ignored on continuation at tool layer
        json!({
            "session_id": sid,
            "prompt": "continue analysis",
            "subagent_type": "write-agent"
        }),
        // Unknown subagent_type is also ignored on continuation at tool layer
        json!({
            "session_id": sid,
            "prompt": "continue in background",
            "subagent_type": "nonexistent-type",
            "run_in_background": true
        }),
    ];

    for case in &cases {
        let raw = case.to_string();
        assert_eq!(
            tool.plan_analyze_check(&raw),
            PlanAnalyzeDecision::DelegateToToolCheck,
            "must delegate continuation in PlanAnalyze: {raw}"
        );
        assert_eq!(
            tool.execute(&ctx_plan, &raw).await.unwrap(),
            "[agent: completed] done"
        );
        assert_eq!(
            registry.dispatch(&ctx_plan, "agent", &raw).await.unwrap(),
            "[agent: completed] done"
        );
    }

    // Contrast: fresh spawn (no session_id) under PlanAnalyze still rejects general-purpose & write-agent
    for ty in ["general-purpose", "write-agent"] {
        let raw = json!({
            "description": "fresh",
            "prompt": "run",
            "subagent_type": ty
        })
        .to_string();
        assert!(tool.execute(&ctx_plan, &raw).await.unwrap_err().is_denied());
        assert!(
            registry
                .dispatch(&ctx_plan, "agent", &raw)
                .await
                .unwrap_err()
                .is_denied()
        );
    }

    let calls = spawner.0.lock().unwrap();
    assert_eq!(calls.len(), 6);
    assert!(calls.iter().all(|c| c.session_id == sid));
    assert!(!calls[0].background);
    assert!(calls[4].background);
}

#[test]
fn wireformat_background_and_continuation_helpers_and_truncation_boundaries() {
    let full_new = "20261224-000000-newnewnew";
    let full_old = "20261224-000000-oldoldold";

    // format_continued
    let continued = format_continued(full_new, full_old, "  Headline  \nLine 2", 3, 150);
    assert_eq!(
        continued,
        "[agent: completed] Headline\n\n  Headline  \nLine 2\n\n— sub-sid: newnewnew · resumed-from: oldoldold · turns: 3 · tokens: 150"
    );

    // format_background_started
    assert_eq!(
        format_background_started(full_new, "scan repository"),
        format!(
            "[agent: background started sub-sid={full_new}] scan repository\n\n— runner active; final summary will arrive as a <context> note on a later turn (or on resume). Track via /agents."
        )
    );

    // format_background_done: None, Some(""), and Some(old)
    assert_eq!(
        format_background_done(full_new, None, "Summary", 2, 99),
        format!(
            "[agent: background done sub-sid={full_new}] Summary\n\nSummary\n\n— sub-sid: newnewnew · turns: 2 · tokens: 99"
        )
    );
    assert_eq!(
        format_background_done(full_new, Some(""), "Summary", 2, 99),
        format_background_done(full_new, None, "Summary", 2, 99)
    );
    assert_eq!(
        format_background_done(full_new, Some(full_old), "Summary", 2, 99),
        format!(
            "[agent: background done sub-sid={full_new}] Summary\n\nSummary\n\n— sub-sid: newnewnew · resumed-from: oldoldold · turns: 2 · tokens: 99"
        )
    );

    // format_background_failed: with and without hint
    assert_eq!(
        format_background_failed(full_new, "spawn_error", "bad route"),
        "[agent: background failed reason=spawn_error] bad route\n\n— sub-sid: newnewnew"
    );
    assert_eq!(
        format_background_failed(full_new, "cancelled", ""),
        "[agent: background failed reason=cancelled]\n\n— sub-sid: newnewnew"
    );

    // format_background_resumed: no "turns:", has "— delivered on session resume", filters Some("")
    let resumed_none = format_background_resumed(full_new, None, "Resumed summary", 420);
    assert_eq!(
        resumed_none,
        format!(
            "[agent: background done sub-sid={full_new}] Resumed summary\n\nResumed summary\n\n— sub-sid: newnewnew · tokens: 420 — delivered on session resume"
        )
    );
    assert!(!resumed_none.contains("turns:"));
    assert_eq!(
        format_background_resumed(full_new, Some(""), "Resumed summary", 420),
        resumed_none
    );
    assert_eq!(
        format_background_resumed(full_new, Some(full_old), "Resumed summary", 420),
        format!(
            "[agent: background done sub-sid={full_new}] Resumed summary\n\nResumed summary\n\n— sub-sid: newnewnew · resumed-from: oldoldold · tokens: 420 — delivered on session resume"
        )
    );

    // format_background_lost: orphaned vs completed, with/without description
    assert_eq!(
        format_background_lost(full_new, "orphaned", "watch logs"),
        format!(
            "[agent: background lost sub-sid={full_new}] status=orphaned — watch logs\n\n— no summary available (owning process died before this run finished); check /agents or re-spawn the task if still needed."
        )
    );
    assert_eq!(
        format_background_lost(full_new, "completed", ""),
        format!(
            "[agent: background lost sub-sid={full_new}] status=completed\n\n— no summary available (transcript missing); check /agents or re-spawn the task if still needed."
        )
    );
    assert_eq!(
        format_background_lost(full_new, "completed", "build"),
        format!(
            "[agent: background lost sub-sid={full_new}] status=completed — build\n\n— no summary available (transcript missing); check /agents or re-spawn the task if still needed."
        )
    );

    // 4096-byte UTF-8 boundary truncation across continued / background_done / background_resumed
    let exact_4096 = "a".repeat(4096);
    let exact_headline = "a".repeat(120);
    assert_eq!(
        format_background_done(full_new, None, &exact_4096, 1, 10),
        format!(
            "[agent: background done sub-sid={full_new}] {exact_headline}\n\n{exact_4096}\n\n— sub-sid: newnewnew · turns: 1 · tokens: 10"
        )
    );

    let crossing = format!("aa{}", "中".repeat(1365)); // 2 + 4095 = 4097 bytes
    assert_eq!(crossing.len(), 4097);
    let expected_head = format!("aa{}", "中".repeat(39)); // 2 + 117 = 119 bytes <= 120
    let expected_body = format!("aa{}", "中".repeat(1364)); // 2 + 4092 = 4094 bytes <= 4096
    assert_eq!(
        format_continued(full_new, full_old, &crossing, 1, 5),
        format!(
            "[agent: completed] {expected_head}\n\n{expected_body}\n…(truncated)\n\n— sub-sid: newnewnew · resumed-from: oldoldold · turns: 1 · tokens: 5"
        )
    );
    assert_eq!(
        format_background_done(full_new, Some(full_old), &crossing, 1, 5),
        format!(
            "[agent: background done sub-sid={full_new}] {expected_head}\n\n{expected_body}\n…(truncated)\n\n— sub-sid: newnewnew · resumed-from: oldoldold · turns: 1 · tokens: 5"
        )
    );
    assert_eq!(
        format_background_resumed(full_new, Some(full_old), &crossing, 5),
        format!(
            "[agent: background done sub-sid={full_new}] {expected_head}\n\n{expected_body}\n…(truncated)\n\n— sub-sid: newnewnew · resumed-from: oldoldold · tokens: 5 — delivered on session resume"
        )
    );
}

#[tokio::test]
async fn plan_analyze_fresh_background_allows_readonly_and_denies_write_types() {
    let spawner = Arc::new(Spawns::default());
    let definitions = templates([Definition {
        name: "write-agent".into(),
        description: "Write-capable agent".into(),
        body: "Edit files".into(),
        origin: Origin::Project,
        ..Default::default()
    }]);
    let tool = Arc::new(AgentTool::new(definitions, spawner.clone()));
    let mut registry = Registry::new();
    registry.register(tool.clone()).unwrap();
    let ctx_plan = ctx(Workflow::PlanAnalyze);

    for ro in ["explore", "plan"] {
        let raw = json!({
            "description": format!("bg {ro}"),
            "prompt": "inspect codebase",
            "subagent_type": ro,
            "run_in_background": true
        })
        .to_string();
        assert_eq!(tool.plan_analyze_check(&raw), PlanAnalyzeDecision::Allow);
        assert_eq!(
            tool.execute(&ctx_plan, &raw).await.unwrap(),
            "[agent: completed] done"
        );
        assert_eq!(
            registry.dispatch(&ctx_plan, "agent", &raw).await.unwrap(),
            "[agent: completed] done"
        );
    }

    for rw in ["general-purpose", "write-agent"] {
        let raw = json!({
            "description": format!("bg {rw}"),
            "prompt": "edit codebase",
            "subagent_type": rw,
            "run_in_background": true
        })
        .to_string();
        assert!(matches!(
            tool.plan_analyze_check(&raw),
            PlanAnalyzeDecision::Deny { .. }
        ));
        assert!(tool.execute(&ctx_plan, &raw).await.unwrap_err().is_denied());
        assert!(
            registry
                .dispatch(&ctx_plan, "agent", &raw)
                .await
                .unwrap_err()
                .is_denied()
        );
    }

    let calls = spawner.0.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert!(
        calls
            .iter()
            .all(|req| req.background && req.session_id.is_empty())
    );
    assert_eq!(calls[0].agent_type, "explore");
    assert_eq!(calls[2].agent_type, "plan");
}

#[tokio::test]
async fn session_tasks_background_handshake_exits_immediately_and_drop_drains_on_shutdown() {
    use arbitrate_state::skill::SkillSet;
    use arbitrate_tools::{
        askuser, bgjob,
        cancel::CancelSource,
        lspclient,
        tools::{
            BuiltinDependencies, DynamicSessionSlots, MemoryDependencies, SessionOptions,
            assemble_session_with_slots, bash, plan, propose, skillinstall,
        },
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::sync::Notify;

    struct NoSink;
    impl propose::Sink for NoSink {
        fn approved(&self, _: &[String], _: bool) {}
        fn adjust_requested(&self, _: &str) {}
        fn cancelled(&self) {}
    }

    struct HandshakeSpawner {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        finished: Arc<AtomicBool>,
        block_handshake: AtomicBool,
    }

    impl AgentSpawner for HandshakeSpawner {
        fn spawn(&self, _ctx: ExecContext, request: SpawnRequest) -> SpawnFuture<'_> {
            let block = self.block_handshake.load(Ordering::SeqCst);
            let entered = self.entered.clone();
            let release = self.release.clone();
            let finished = self.finished.clone();
            Box::pin(async move {
                assert!(request.background);
                if block {
                    entered.notify_one();
                    release.notified().await;
                    finished.store(true, Ordering::SeqCst);
                }
                Ok(SpawnResult {
                    subagent_id: "20261225-000000-abcdef0123456789".into(),
                    status: SpawnStatus::BackgroundStarted,
                    output:
                        "[agent: background started sub-sid=20261225-000000-abcdef0123456789] ok"
                            .into(),
                    diagnostics: Vec::new(),
                })
            })
        }
    }

    let make_session = |spawner: Arc<dyn AgentSpawner>| async move {
        let (_src, cancel) = CancelSource::new();
        let deps = BuiltinDependencies {
            worktrees: None,
            ask_user: Arc::new(askuser::Policy::new(askuser::Mode::Disabled)),
            proposal_sink: Arc::new(NoSink),
            proposal: Default::default(),
            plan: Arc::new(plan::Plan::new(None)),
            jobs: Arc::new(bgjob::Manager::new()),
            lsp: Arc::new(lspclient::Manager::new(".")),
            bash: bash::BashOptions::default(),
            skills: Arc::new(SkillSet::new()),
            skill_stats: None,
            skill_install: skillinstall::SkillInstallOptions {
                cwd: PathBuf::from("."),
                user_skills_dir: PathBuf::from("."),
                tarball_fetcher: None,
                git_fetcher: None,
            },
            memory: MemoryDependencies {
                project: None,
                clock: Arc::new(|| 1_700_000_000),
                enqueue: None,
            },
            deepseek: None,
        };
        let slots = DynamicSessionSlots {
            agent: Some((templates([]), spawner)),
            ..Default::default()
        };
        assemble_session_with_slots(
            Registry::new(),
            deps,
            slots,
            SessionOptions::default(),
            None,
            &cancel,
        )
        .await
        .unwrap()
    };

    // 1. Immediate background handshake completes and leaves SessionTasks idle so shutdown returns immediately.
    let fast_spawner = Arc::new(HandshakeSpawner {
        entered: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
        finished: Arc::new(AtomicBool::new(false)),
        block_handshake: AtomicBool::new(false),
    });
    let session = make_session(fast_spawner).await;
    let reply = session
        .registry()
        .dispatch(
            &ctx(Workflow::None),
            "agent",
            r#"{"description":"bg fast","prompt":"work","run_in_background":true}"#,
        )
        .await
        .unwrap();
    assert!(reply.starts_with("[agent: background started"), "{reply}");
    tokio::time::timeout(Duration::from_secs(2), session.shutdown())
        .await
        .expect("shutdown must not block after background handshake returned");

    // 2. Dropping caller during in-flight handshake still keeps SessionTasks tracking until handshake drains.
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let finished = Arc::new(AtomicBool::new(false));
    let slow_spawner = Arc::new(HandshakeSpawner {
        entered: entered.clone(),
        release: release.clone(),
        finished: finished.clone(),
        block_handshake: AtomicBool::new(true),
    });
    let session2 = Arc::new(make_session(slow_spawner).await);
    let call_task = {
        let session2 = session2.clone();
        tokio::spawn(async move {
            session2
                .registry()
                .dispatch(
                    &ctx(Workflow::None),
                    "agent",
                    r#"{"description":"bg slow","prompt":"work","run_in_background":true}"#,
                )
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    call_task.abort();
    let _ = call_task.await;

    let shutdown_task = tokio::spawn(async move { session2.shutdown().await });
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(
        !shutdown_task.is_finished(),
        "Session::shutdown must wait for dropped in-flight handshake task"
    );
    release.notify_one();
    let errs = tokio::time::timeout(Duration::from_secs(2), shutdown_task)
        .await
        .expect("shutdown must drain once handshake completes")
        .unwrap();
    assert_eq!(
        errs,
        vec!["agent: subagent 20261225-000000-abcdef0123456789 BackgroundStarted"]
    );
    assert!(finished.load(Ordering::SeqCst));
}
