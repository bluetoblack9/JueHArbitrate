mod support;
#[path = "support/tools.rs"]
mod tools;
use arbitrate_agent::session::{SessionBuilder, Storage};
use arbitrate_core::paths::Paths;
use arbitrate_tools::{cancel::CancelSource, permission::Preference};
use support::*;
use tools::Dir;
#[tokio::test]
async fn no_save_exercises_read_paths_without_writes() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("user"));
    let (_s, c) = CancelSource::new();
    let mut previous = String::new();
    for _ in 0..2 {
        let script = Script::new(vec![vec![done("stop")], answer("ok"), answer("short")]);
        let rt = SessionBuilder::new(
            &paths,
            &dir.0,
            script.config(),
            Preference::Ask,
            "Friday, 2026-12-11",
        )
        .unwrap()
        .start(Storage::Memory(None), &c)
        .await
        .unwrap();
        assert_ne!(rt.id, previous);
        previous = rt.id.clone();
        run(&rt.agent, "question").await;
        rt.agent.summarise(&c).await.unwrap();
        {
            let requests = script.requests.lock().unwrap();
            assert_eq!(requests.len(), 3);
            assert!(
                requests
                    .iter()
                    .all(|r| r.session_id == rt.id && !r.session_id.is_empty())
            );
            assert!(
                requests[0].messages[0]
                    .content
                    .contains("Friday, 2026-12-11")
            );
            assert!(requests[0].tools.iter().any(|t| t.name == "read"));
            assert!(
                !requests[0]
                    .tools
                    .iter()
                    .any(|t| t.name.starts_with("memory_") || t.name == "think")
            );
        }
        assert_eq!(rt.tracker.cumulative().total_tokens, 7);
        assert!(rt.shutdown().await.is_empty());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }
}

#[path = "support/http.rs"]
mod http;
use arbitrate_agent::{AgentConfig, Lane};
use arbitrate_llm::{CompatibleProvider, OpenAiProvider, transport::TransportClient};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

fn opencode(server: &http::MockHttp) -> AgentConfig {
    let inner = OpenAiProvider::with_options(
        "".into(),
        format!("http://{}/chat/completions", server.addr)
            .parse()
            .unwrap(),
        TransportClient::new(Default::default(), false).unwrap(),
        Duration::from_secs(3),
    )
    .unwrap();
    let mut cfg = AgentConfig::new(
        Lane::Provider(Arc::new(CompatibleProvider::new("OpenCode".into(), inner))),
        "model",
    );
    cfg.retry_backoff = Duration::ZERO;
    cfg
}

#[tokio::test]
async fn opencode_headers_follow_session_for_chat_retry_and_summary() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let (_source, c) = CancelSource::new();
    let server = http::MockHttp::start(
        ["", "reply", "brief", "new", "a", "b", "c"]
            .map(|s| http::response(s, "stop"))
            .to_vec(),
    );
    let mut expected = Vec::new();
    for first in [true, false] {
        let rt = SessionBuilder::new(&paths, &dir.0, opencode(&server), Preference::Ask, "date")
            .unwrap()
            .start(Storage::Memory(None), &c)
            .await
            .unwrap();
        assert!(!rt.id.is_empty());
        assert!(!expected.contains(&Some(rt.id.clone())));
        run(&rt.agent, "hello").await;
        expected.push(Some(rt.id.clone()));
        if first {
            assert_eq!(rt.agent.summarise(&c).await.unwrap().0, "brief");
            expected.extend([Some(rt.id.clone()), Some(rt.id.clone())]);
        }
        rt.shutdown().await;
    }
    let mut cfg = opencode(&server);
    let id = Arc::new(Mutex::new(String::new()));
    let read = id.clone();
    cfg.session_id = Some(Arc::new(move || read.lock().unwrap().clone()));
    let a = arbitrate_agent::Agent::new(cfg, vec![]);
    for next in ["one", "two", ""] {
        *id.lock().unwrap() = next.into();
        run(&a, "hello").await;
        expected.push((!next.is_empty()).then(|| next.into()));
    }
    let requests = server.requests.lock().unwrap();
    let headers = requests
        .iter()
        .map(|r| {
            r.headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("x-opencode-session"))
                .map(|(_, v)| String::from_utf8(v.clone()).unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(headers, expected);
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
}

use arbitrate_state::{
    checkpoint::{CheckpointConfig, CheckpointManager, GitOutput, GitRunner},
    session::{Session, Store},
};
#[derive(Default)]
struct Git(Mutex<Vec<String>>);
impl GitRunner for Git {
    fn run(&self, _: &std::path::Path, args: &[&str]) -> std::io::Result<GitOutput> {
        let stdout = match args {
            ["rev-parse", "--is-inside-work-tree"] => "true".into(),
            ["stash", "create", label] => {
                self.0.lock().unwrap().push(label.to_string());
                "a".repeat(40)
            }
            _ => String::new(),
        };
        // An absent ref has no for-each-ref output and is not symbolic.
        let status = i32::from(matches!(args, ["symbolic-ref", "--quiet", _]));
        Ok(GitOutput {
            status,
            stdout,
            stderr: String::new(),
        })
    }
}
#[tokio::test]
async fn checkpoint_shared_between_turn_hook_and_writes() {
    for deny in [true, false] {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let session = Session::new("model", "", "", false, false).unwrap();
        let git = Arc::new(Git::default());
        let write = |id: &str| call(id, "write", &format!(r#"{{"path":"{id}","content":"ok"}}"#));
        let script = Script::new(vec![
            vec![write("a"), write("b"), done("tool_calls")],
            vec![write("c"), done("tool_calls")],
            answer("done"),
        ]);
        let mut cfg = script.config();
        cfg.checkpoint = Some(Arc::new(CheckpointManager::new(CheckpointConfig {
            root: dir.0.join("state"),
            session_id: session.id.clone(),
            project_abs: dir.0.clone(),
            cwd: dir.0.clone(),
            keep_on_exit: true,
            sink: None,
            git: Some(git.clone()),
            clock: None,
        })));
        let (_source, c) = CancelSource::new();
        let b = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Ask, "date").unwrap();
        if deny {
            b.policy
                .set_workflow(arbitrate_tools::permission::Workflow::PlanAnalyze);
        }
        let rt = b
            .start(
                Storage::Save(
                    Store::at(paths.sessions())
                        .unwrap()
                        .create(session)
                        .unwrap(),
                ),
                &c,
            )
            .await
            .unwrap();
        let events = run(&rt.agent, "write").await;
        for f in ["a", "b", "c"] {
            assert_eq!(dir.0.join(f).exists(), !deny, "{events:?}");
        }
        assert_eq!(
            git.0.lock().unwrap().len(),
            if deny { 0 } else { 2 },
            "{events:?}"
        );
        rt.shutdown().await;
    }
}

#[tokio::test]
async fn lane_switch_keeps_session_resources_and_recomputes_limits() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let (_source, c) = CancelSource::new();
    let server = http::MockHttp::start(vec![
        http::response("first", "stop"),
        http::response("second", "stop"),
    ]);
    let mut cfg = http::deep(&server);
    let original = cfg.lane.clone();
    cfg.effort = "max".into();
    let settings = cfg.think_settings.clone();
    let mut b = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Ask, "date").unwrap();
    b.options.whitelist = "read";
    let mut rt = b.start(Storage::Memory(None), &c).await.unwrap();
    let tools = rt.tools.clone();
    let prefix = rt.agent.messages()[0].clone();
    let schema = serde_json::to_vec(tools.registry().wire()).unwrap();
    run(&rt.agent, "go").await;
    let generic = Script::new(vec![answer("middle")]);
    rt.agent
        .set_lane(Lane::Provider(generic.clone()), "alternate")
        .unwrap();
    run(&rt.agent, "more").await;
    {
        let requests = generic.requests.lock().unwrap();
        assert_eq!(requests[0].messages[0].content, prefix.content);
        assert_eq!(requests[0].tools[0].name, "read");
        assert_eq!(requests[0].max_tokens, 16384);
    }
    rt.agent.set_lane(original, "next-model").unwrap();
    rt.agent.set_effort("high").unwrap();
    assert_eq!(settings.read().unwrap().model, "next-model");
    assert_eq!(settings.read().unwrap().effort, "high");
    run(&rt.agent, "next").await;
    let first = http::body(&server, 0);
    let second = http::body(&server, 1);
    assert_eq!(first["max_tokens"], 65536);
    assert_eq!(second["max_tokens"], 16384);
    assert_eq!(second["reasoning_effort"], "high");
    assert_eq!(second["thinking"]["type"], "enabled");
    assert!(second.get("safety_check").is_none());
    assert_eq!(first["messages"][0], second["messages"][0]);
    assert_eq!(first["tools"], second["tools"]);
    assert!(Arc::ptr_eq(&tools, &rt.tools));
    assert_eq!(
        schema,
        serde_json::to_vec(rt.tools.registry().wire()).unwrap()
    );
    assert_eq!(rt.tracker.turns().len(), 3);
    rt.shutdown().await;
}

#[tokio::test]
async fn legacy_only_configuration_is_ignored_without_creating_new_paths() {
    let dir = Dir::new();
    let old = dir.0.join(".seek");
    std::fs::create_dir(&old).unwrap();
    for name in ["hooks.toml", "mcp.json", "config.json"] {
        std::fs::write(old.join(name), "broken legacy bytes").unwrap();
    }
    let paths = Paths::from_root(dir.0.join("empty-user"));
    let script = Script::new(vec![answer("ok")]);
    let (_source, c) = CancelSource::new();
    let mut b =
        SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Ask, "date").unwrap();
    let mut deny =
        |_: arbitrate_agent::hooksconfig::TrustPreview<'_>| panic!("unexpected legacy resource");
    b.approve = Some(&mut deny);
    let rt = b.start(Storage::Memory(None), &c).await.unwrap();
    assert!(rt.diagnostics.is_empty());
    assert!(rt.tools.mcp_section().is_empty());
    run(&rt.agent, "hi").await;
    assert!(rt.shutdown().await.is_empty());
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(&old).unwrap().count(), 3);
    for name in ["hooks.toml", "mcp.json", "config.json"] {
        assert_eq!(
            std::fs::read(old.join(name)).unwrap(),
            b"broken legacy bytes"
        );
    }
}

#[tokio::test]
async fn rejected_new_session_leaves_no_files() {
    use arbitrate_agent::session::SessionStartError;

    for name in [
        "unknown",
        "agent",
        "enter_worktree",
        "exit_worktree",
        "schedule_wakeup",
        "read",
    ] {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let store = Store::at(paths.sessions()).unwrap();
        let session = Session::new("model", "", "", false, false).unwrap();
        let (source, cancel) = CancelSource::new();
        let mut builder = SessionBuilder::new(
            &paths,
            &dir.0,
            Script::new(vec![]).config(),
            Preference::Deny,
            "date",
        )
        .unwrap();
        builder.options.whitelist = name;
        if name == "read" {
            source.cancel();
        }
        let result = builder
            .start_detailed(Storage::Create { store, session }, &cancel)
            .await;
        if name == "read" {
            assert!(matches!(result, Err(SessionStartError::Cancelled)));
        } else {
            assert!(
                matches!(result, Err(SessionStartError::UnknownTools(message)) if message.starts_with(&format!("-tools: unknown tool(s): {name}\navailable tools: ")))
            );
        }
        assert!(
            !paths.sessions().exists() || std::fs::read_dir(paths.sessions()).unwrap().count() == 0
        );
    }
}

#[tokio::test]
async fn resumed_tool_warning_compares_sets_and_ignores_missing_metadata() {
    for (prior, warn) in [
        (vec!["read"], true),
        (vec!["read", "grep", "grep"], false),
        (vec![], false),
    ] {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let mut session = Session::new("model", "", "", false, false).unwrap();
        session.tools = prior.into_iter().map(str::to_owned).collect();
        let (_, cancel) = CancelSource::new();
        let mut builder = SessionBuilder::new(
            &paths,
            &dir.0,
            Script::new(vec![]).config(),
            Preference::Deny,
            "date",
        )
        .unwrap();
        builder.options.whitelist = "grep,read";
        let rt = builder
            .start(Storage::Memory(Some(session)), &cancel)
            .await
            .unwrap();
        assert_eq!(
            rt.diagnostics
                .iter()
                .any(|m| m == "tools: 工具集变了，缓存会失效一次"),
            warn
        );
        rt.shutdown().await;
    }
}

#[tokio::test]
async fn explicit_plan_overrides_a_replayed_approval() {
    use arbitrate_core::types::{Message, ToolCall};
    use arbitrate_tools::permission::Workflow;

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let mut session = Session::new("model", "", "", false, false).unwrap();
    session.messages = vec![
        Message {
            role: "assistant".into(),
            tool_calls: vec![ToolCall {
                id: "proposal".into(),
                name: "propose".into(),
                arguments: r#"{"steps":["first","second"]}"#.into(),
                ..Default::default()
            }],
            ..Default::default()
        },
        Message {
            role: "tool".into(),
            name: "propose".into(),
            tool_call_id: "proposal".into(),
            content: "[plan: approved]".into(),
            ..Default::default()
        },
    ];
    session.committed_message_count = session.messages.len();
    let (_, cancel) = CancelSource::new();
    for (explicit, expected) in [
        (false, Workflow::PlanExecute),
        (true, Workflow::PlanAnalyze),
    ] {
        let mut builder = SessionBuilder::new(
            &paths,
            &dir.0,
            Script::new(vec![]).config(),
            Preference::Deny,
            "date",
        )
        .unwrap();
        builder.explicit_plan = explicit;
        let rt = builder
            .start(Storage::Memory(Some(session.clone())), &cancel)
            .await
            .unwrap();
        assert_eq!(rt.bridge.policy.workflow(), expected);
        assert!(!rt.bridge.policy.pre_approved());
        assert_eq!(rt.bridge.plan.snapshot().0[0].text, "first");
        rt.shutdown().await;
    }
}

#[tokio::test]
async fn shutdown_cleans_file_checkpoints_unless_kept() {
    for keep in [false, true] {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let store = Store::at(paths.sessions()).unwrap();
        let session = Session::new("model", "", "", false, false).unwrap();
        let checkpoint = Arc::new(CheckpointManager::new(CheckpointConfig {
            root: paths.root().to_owned(),
            session_id: session.id.clone(),
            project_abs: dir.0.clone(),
            cwd: dir.0.clone(),
            keep_on_exit: keep,
            sink: None,
            git: None,
            clock: None,
        }));
        let script = Script::new(vec![
            vec![
                call("w", "write", r#"{"path":"file","content":"new"}"#),
                done("tool_calls"),
            ],
            answer("done"),
        ]);
        let mut config = script.config();
        config.checkpoint = Some(checkpoint.clone());
        let (_, cancel) = CancelSource::new();
        let rt = SessionBuilder::new(&paths, &dir.0, config, Preference::Ask, "date")
            .unwrap()
            .start(Storage::Create { store, session }, &cancel)
            .await
            .unwrap();
        run(&rt.agent, "write").await;
        assert_eq!(std::fs::read_to_string(dir.0.join("file")).unwrap(), "new");
        let checkpoint_dir = checkpoint.file_checkpoint_dir().unwrap();
        assert!(checkpoint_dir.is_dir());
        rt.shutdown().await;
        assert_eq!(checkpoint_dir.is_dir(), keep);
    }
}

#[tokio::test]
async fn cancellation_in_start_hook_releases_the_writer_and_skips_creation() {
    use arbitrate_agent::{
        hooks::{HookFuture, Observer, SessionStartEvent},
        session::SessionStartError,
    };
    use arbitrate_tools::cancel::CancelSignal;

    struct CancelOnStart(CancelSource);
    impl Observer<SessionStartEvent> for CancelOnStart {
        fn observe<'a>(
            &'a self,
            _: &'a SessionStartEvent,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ()> {
            Box::pin(async { self.0.cancel() })
        }
    }

    for resume in [false, true] {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let store = Store::at(paths.sessions()).unwrap();
        let session = Session::new("model", "", "", false, false).unwrap();
        let id = session.id.clone();
        let storage = if resume {
            Storage::Save(store.create(session).unwrap())
        } else {
            Storage::Create {
                store: store.clone(),
                session,
            }
        };
        let (source, cancel) = CancelSource::new();
        let mut config = Script::new(vec![]).config();
        config
            .hooks
            .register_session_start("cancel", Arc::new(CancelOnStart(source)));
        let result = SessionBuilder::new(&paths, &dir.0, config, Preference::Deny, "date")
            .unwrap()
            .start_detailed(storage, &cancel)
            .await;
        assert!(matches!(result, Err(SessionStartError::Cancelled)));
        if resume {
            assert!(store.open_for_resume(&id).is_ok());
        } else {
            assert!(!paths.sessions().exists());
        }
    }
}

#[tokio::test]
async fn checkpoint_cleanup_reports_warning_before_releasing_the_writer() {
    use arbitrate_state::{checkpoint::CheckpointSink, session::SessionError};

    struct Warnings {
        store: Store,
        id: String,
        messages: Mutex<Vec<String>>,
    }
    impl CheckpointSink for Warnings {
        fn warn(&self, message: &str) {
            assert!(matches!(
                self.store.open_for_resume(&self.id),
                Err(SessionError::Locked { .. })
            ));
            self.messages.lock().unwrap().push(message.into());
        }
    }

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let session = Session::new("model", "", "", false, false).unwrap();
    let id = session.id.clone();
    let warnings = Arc::new(Warnings {
        store: store.clone(),
        id: id.clone(),
        messages: Mutex::default(),
    });
    let checkpoint = Arc::new(CheckpointManager::new(CheckpointConfig {
        root: paths.root().to_owned(),
        session_id: id.clone(),
        project_abs: dir.0.clone(),
        cwd: dir.0.clone(),
        keep_on_exit: false,
        sink: Some(warnings.clone()),
        git: None,
        clock: None,
    }));
    let invalid_dir = checkpoint.file_checkpoint_dir().unwrap();
    std::fs::create_dir_all(invalid_dir.parent().unwrap()).unwrap();
    std::fs::write(&invalid_dir, "invalid checkpoint directory").unwrap();
    let mut config = Script::new(vec![]).config();
    config.checkpoint = Some(checkpoint);
    let (_, cancel) = CancelSource::new();
    let runtime = SessionBuilder::new(&paths, &dir.0, config, Preference::Deny, "date")
        .unwrap()
        .start(
            Storage::Create {
                store: store.clone(),
                session,
            },
            &cancel,
        )
        .await
        .unwrap();
    let shutdown = runtime.shutdown().await;
    assert!(shutdown.is_empty(), "{shutdown:?}");
    assert!(warnings.messages.lock().unwrap()[0].contains("checkpoint session cleanup"));
    assert!(store.open_for_resume(&id).is_ok());
}

#[tokio::test]
async fn cancelled_hook_approval_stops_before_mcp_approval() {
    use arbitrate_agent::{hooksconfig::TrustPreview, session::SessionStartError};
    use arbitrate_core::paths::{canonical_project_root, project_hooks_toml, project_mcp_json};

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let hooks = project_hooks_toml(&cwd);
    std::fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    std::fs::write(
        &hooks,
        "[[session_start]]\nname = 'fixture'\ncommand = 'true'\n",
    )
    .unwrap();
    std::fs::write(
        project_mcp_json(&cwd),
        r#"{"mcpServers":{"fixture":{"command":"unused"}}}"#,
    )
    .unwrap();

    let store = Store::at(paths.sessions()).unwrap();
    let session = Session::new("model", "", "", false, false).unwrap();
    let (source, cancel) = CancelSource::new();
    let mut approve = |preview: TrustPreview<'_>| {
        assert_eq!(preview.path, hooks);
        source.cancel();
        false
    };
    let mut builder = SessionBuilder::new(
        &paths,
        &cwd,
        Script::new(vec![]).config(),
        Preference::Deny,
        "date",
    )
    .unwrap();
    builder.approve = Some(&mut approve);
    let result = builder
        .start_detailed(Storage::Create { store, session }, &cancel)
        .await;
    assert!(matches!(result, Err(SessionStartError::Cancelled)));
    assert!(!paths.sessions().exists());
}

#[tokio::test]
async fn create_storage_rejects_non_empty_messages_and_nonzero_committed_count() {
    use arbitrate_agent::session::SessionStartError;
    use arbitrate_core::paths::canonical_project_root;

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let (_, cancel) = CancelSource::new();

    let store = Store::at(paths.sessions()).unwrap();
    let mut with_messages = Session::new("model", "", "", false, false).unwrap();
    with_messages.messages.push(arbitrate_core::types::Message {
        role: "user".into(),
        content: "hi".into(),
        ..Default::default()
    });
    let builder = SessionBuilder::new(
        &paths,
        &cwd,
        Script::new(vec![]).config(),
        Preference::Deny,
        "date",
    )
    .unwrap();
    let err = builder
        .start_detailed(
            Storage::Create {
                store,
                session: with_messages,
            },
            &cancel,
        )
        .await
        .err()
        .expect("non-empty create storage must fail");
    assert!(matches!(err, SessionStartError::Other(_)));
    assert!(!paths.sessions().exists());

    let store = Store::at(paths.sessions()).unwrap();
    let mut with_count = Session::new("model", "", "", false, false).unwrap();
    with_count.committed_message_count = 1;
    let builder = SessionBuilder::new(
        &paths,
        &cwd,
        Script::new(vec![]).config(),
        Preference::Deny,
        "date",
    )
    .unwrap();
    let err = builder
        .start_detailed(
            Storage::Create {
                store,
                session: with_count,
            },
            &cancel,
        )
        .await
        .err()
        .expect("nonzero committed_message_count create storage must fail");
    assert!(matches!(err, SessionStartError::Other(_)));
    assert!(!paths.sessions().exists());
}

#[tokio::test]
async fn cancelled_during_mcp_approval_stops_before_create_and_store_collision_shuts_down() {
    use arbitrate_agent::{hooksconfig::TrustPreview, session::SessionStartError};
    use arbitrate_core::paths::{canonical_project_root, project_mcp_json};

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let mcp_path = project_mcp_json(&cwd);
    std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
    std::fs::write(
        &mcp_path,
        r#"{"mcpServers":{"fixture":{"command":"unused"}}}"#,
    )
    .unwrap();

    // Guard 3: cancel inside MCP approval before assemble_session finishes.
    let store = Store::at(paths.sessions()).unwrap();
    let session = Session::new("model", "", "", false, false).unwrap();
    let (source, cancel) = CancelSource::new();
    let mut approve = |preview: TrustPreview<'_>| {
        assert_eq!(preview.path, mcp_path);
        source.cancel();
        true
    };
    let mut builder = SessionBuilder::new(
        &paths,
        &cwd,
        Script::new(vec![]).config(),
        Preference::Deny,
        "date",
    )
    .unwrap();
    builder.approve = Some(&mut approve);
    let result = builder
        .start_detailed(Storage::Create { store, session }, &cancel)
        .await;
    assert!(matches!(result, Err(SessionStartError::Cancelled)));
    assert!(!paths.sessions().exists());

    // Store::create collision (AlreadyExists) shuts down acquired resources and preserves original bytes.
    std::fs::remove_file(&mcp_path).unwrap();
    let store = Store::at(paths.sessions()).unwrap();
    let existing = Session::new("model", "", "", false, false).unwrap();
    let id = existing.id.clone();
    let existing_writer = store.create(existing).unwrap();
    drop(existing_writer);
    let jsonl = paths.sessions().join(format!("{id}.jsonl"));
    let before = std::fs::read(&jsonl).unwrap();

    let mut duplicate = Session::new("model", "", "", false, false).unwrap();
    duplicate.id = id.clone();
    let (_, live_cancel) = CancelSource::new();
    let builder = SessionBuilder::new(
        &paths,
        &cwd,
        Script::new(vec![]).config(),
        Preference::Deny,
        "date",
    )
    .unwrap();
    let err = builder
        .start_detailed(
            Storage::Create {
                store: store.clone(),
                session: duplicate,
            },
            &live_cancel,
        )
        .await
        .err()
        .expect("duplicate id create must fail");
    assert!(matches!(err, SessionStartError::Other(_)));
    assert_eq!(std::fs::read(&jsonl).unwrap(), before);
    assert!(store.open_for_resume(&id).is_ok());
}

#[tokio::test]
async fn failed_create_and_cancelled_startup_preserve_existing_checkpoints_and_avoid_lock_file() {
    use arbitrate_agent::{
        hooks::{HookFuture, ProcessCommand, ProcessExecutor, ProcessOutput},
        session::SessionStartError,
    };
    use arbitrate_core::paths::{canonical_project_root, project_id};
    use arbitrate_state::checkpoint::{CheckpointConfig, CheckpointManager};
    use arbitrate_tools::{bgjob::CaptureStatus, cancel::CancelSignal};
    use std::sync::Arc;

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let existing = Session::new("model", "", "", false, false).unwrap();
    let id = existing.id.clone();
    drop(store.create(existing).unwrap());

    let project_dir = paths.root().join("projects").join(project_id(&cwd));
    let checkpoints_dir = project_dir.join("sessions").join(&id).join("checkpoints");
    std::fs::create_dir_all(&checkpoints_dir).unwrap();
    let sentinel = checkpoints_dir.join("keep.txt");
    std::fs::write(&sentinel, b"preserved").unwrap();
    let lock_file = project_dir.join(".checkpoint.lock");
    assert!(!lock_file.exists());

    // 1. Storage::Create collision (AlreadyExists) must NOT delete existing checkpoints or create .checkpoint.lock.
    let mut duplicate = Session::new("model", "", "", false, false).unwrap();
    duplicate.id = id.clone();
    let (_, live_cancel) = CancelSource::new();
    let mut builder = SessionBuilder::new(
        &paths,
        &cwd,
        Script::new(vec![]).config(),
        Preference::Deny,
        "date",
    )
    .unwrap();
    builder.config.checkpoint = Some(Arc::new(CheckpointManager::new(CheckpointConfig {
        root: paths.root().to_owned(),
        session_id: id.clone(),
        project_abs: cwd.clone(),
        cwd: cwd.clone(),
        keep_on_exit: false,
        sink: None,
        git: None,
        clock: None,
    })));
    let err = builder
        .start_detailed(
            Storage::Create {
                store: store.clone(),
                session: duplicate,
            },
            &live_cancel,
        )
        .await
        .err()
        .expect("collision must fail");
    assert!(matches!(err, SessionStartError::Other(_)));
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"preserved");
    assert!(!lock_file.exists());

    // 2. Cancellation during SessionStart hook on Storage::Save must NOT delete preserved checkpoints or create .checkpoint.lock.
    let user_hooks = paths.user_hooks_toml();
    std::fs::create_dir_all(user_hooks.parent().unwrap()).unwrap();
    std::fs::write(
        &user_hooks,
        "[[session_start]]\nname = 'cancel-me'\ncommand = 'true'\n",
    )
    .unwrap();
    struct CancellingExec(CancelSource);
    impl ProcessExecutor for CancellingExec {
        fn run<'a>(
            &'a self,
            request: ProcessCommand,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ProcessOutput> {
            let is_syntax = request.args.first().is_some_and(|a| a == "-n");
            Box::pin(async move {
                if !is_syntax {
                    self.0.cancel();
                }
                ProcessOutput {
                    status: CaptureStatus::Exited(0),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    cleanup_error: None,
                }
            })
        }
    }
    let (source, cancel) = CancelSource::new();
    let writer = store.open_for_resume(&id).unwrap().writer;
    let mut builder = SessionBuilder::new(
        &paths,
        &cwd,
        Script::new(vec![]).config(),
        Preference::Deny,
        "date",
    )
    .unwrap();
    builder.executor = Arc::new(CancellingExec(source));
    builder.config.checkpoint = Some(Arc::new(CheckpointManager::new(CheckpointConfig {
        root: paths.root().to_owned(),
        session_id: id.clone(),
        project_abs: cwd.clone(),
        cwd: cwd.clone(),
        keep_on_exit: false,
        sink: None,
        git: None,
        clock: None,
    })));
    let err = builder
        .start_detailed(Storage::Save(writer), &cancel)
        .await
        .err()
        .expect("cancelled startup must fail");
    assert!(matches!(err, SessionStartError::Cancelled));
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"preserved");
    assert!(!lock_file.exists());
    // Writer lock must also be released cleanly after cancelled startup.
    assert!(store.open_for_resume(&id).is_ok());
}
