#[path = "session_runtime/skill_distill.rs"]
mod skill_distill;
mod support;
#[path = "support/tools.rs"]
mod tools;
use arbitrate_agent::session::{SessionBuilder, Storage};
use arbitrate_core::paths::Paths;
use arbitrate_tools::{cancel::CancelSource, permission::Preference};
use support::*;
use tools::Dir;

#[tokio::test]
async fn benchmark_failed_commit_keeps_its_last_published_prefix() {
    use std::{fs, sync::Arc};
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("user"));
    let store = Store::at(paths.sessions()).unwrap();
    let script = Script::new(vec![answer("saved"), answer("lost")]);
    let mut b =
        SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Yolo, "date").unwrap();
    b.persisted_yolo = Some(false);
    b.isolate_benchmark(Arc::new(|_| Some("blocked".into())))
        .unwrap();
    let (_source, cancel) = CancelSource::new();
    let session = Session::new("model", "original", "", false, false).unwrap();
    let id = session.id.clone();
    let rt = b
        .start(
            Storage::Create {
                store: store.clone(),
                session,
            },
            &cancel,
        )
        .await
        .unwrap();
    run(&rt.agent, "first").await;
    let path = paths.sessions().join(format!("{id}.jsonl"));
    let backup = path.with_extension("backup");
    fs::rename(&path, &backup).unwrap();
    fs::create_dir(&path).unwrap();
    run(&rt.agent, "second").await;
    assert!(rt.agent.is_commit_failed());
    assert_eq!(rt.benchmark_usage().0.total_tokens, 7);
    rt.shutdown().await;
    fs::remove_dir(&path).unwrap();
    fs::rename(&backup, &path).unwrap();
    let saved = store.open_for_resume(&id).unwrap().writer;
    assert_eq!(saved.session().turns, 1);
    assert_eq!(saved.session().cwd, "original");
    assert!(!saved.session().yolo);
    assert_eq!(saved.session().usage.total_tokens, 7);
}

#[tokio::test]
async fn benchmark_tracks_restored_usage_and_child_totals_at_commit_time() {
    use arbitrate_core::{cache::Tracker, pricing::Tier, types::Usage};
    use std::sync::Arc;
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("user"));
    let script = Script::new((0..6).map(|_| answer("ok")).collect());
    let mut b =
        SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Yolo, "date").unwrap();
    b.isolate_benchmark(Arc::new(|_| Some("blocked".into())))
        .unwrap();
    let (_source, cancel) = CancelSource::new();
    let mut prior = Session::new("model", "original", "", false, false).unwrap();
    prior.usage.total_tokens = 100;
    prior.turns = 17;
    let rt = b
        .start(Storage::Memory(Some(prior)), &cancel)
        .await
        .unwrap();
    let child = Arc::new(Tracker::new());
    rt.tracker.adopt_child(&child);
    let record = |n| {
        child.record(
            Usage {
                total_tokens: n,
                ..Default::default()
            },
            "model",
            Tier::Standard,
        )
    };
    record(3);
    for _ in 0..5 {
        run(&rt.agent, "turn").await;
    }
    record(11);
    run(&rt.agent, "last").await;
    let (total, fifth) = rt.benchmark_usage();
    assert_eq!(total.total_tokens, 100 + 6 * 7 + 3 + 11);
    assert_eq!(fifth.unwrap().total_tokens, 100 + 5 * 7 + 3);
    rt.shutdown().await;
}

#[tokio::test]
async fn rpc_defers_first_publish_and_does_not_charge_a_truncated_turn() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("user"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_source, cancel) = CancelSource::new();
    let script = Script::new(vec![
        vec![
            arbitrate_llm::Event::TextDelta("partial".into()),
            done("length"),
        ],
        answer("complete"),
        answer("again"),
    ]);
    let mut builder =
        SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Deny, "date").unwrap();
    builder.defer_rpc_commits = true;
    let session = Session::new("model", "", "", false, false).unwrap();
    let id = session.id.clone();
    let rt = builder
        .start(
            Storage::Create {
                store: store.clone(),
                session,
            },
            &cancel,
        )
        .await
        .unwrap();
    assert!(rt.is_saving());
    assert!(store.list().unwrap().0.is_empty());
    let events = run(&rt.agent, "first").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, arbitrate_agent::Event::ErrorEvent { .. }))
    );
    assert!(store.list().unwrap().0.is_empty());
    assert_eq!(rt.tracker.cumulative().total_tokens, 0);
    run(&rt.agent, "second").await;
    let saved = store.load(&id).unwrap().session;
    assert_eq!(saved.turns, 1);
    assert!(saved.messages.iter().any(|m| m.content == "partial"));
    assert_eq!(saved.usage.total_tokens, 7);
    run(&rt.agent, "third").await;
    let saved = store.load(&id).unwrap().session;
    assert_eq!(saved.turns, 2);
    assert_eq!(saved.usage.total_tokens, 14);
    assert_eq!(
        saved
            .messages
            .iter()
            .filter(|m| m.content == "partial")
            .count(),
        1
    );
    rt.shutdown().await;
}

#[tokio::test]
async fn rpc_first_publish_cannot_replace_a_session_created_after_startup() {
    use arbitrate_core::paths::{canonical_project_root, project_id};
    use arbitrate_state::checkpoint::{CheckpointConfig, CheckpointManager};

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("user"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_source, cancel) = CancelSource::new();
    let script = Script::new(vec![answer("ignored")]);
    let mut builder =
        SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Deny, "date").unwrap();
    builder.defer_rpc_commits = true;
    let session = Session::new("model", "", "", false, false).unwrap();
    let cwd = canonical_project_root(&dir.0).unwrap();
    builder.config.checkpoint = Some(std::sync::Arc::new(CheckpointManager::new(
        CheckpointConfig {
            root: paths.root().to_owned(),
            session_id: session.id.clone(),
            project_abs: cwd.clone(),
            cwd: cwd.clone(),
            keep_on_exit: false,
            sink: None,
            git: None,
            clock: None,
        },
    )));
    let rt = builder
        .start(
            Storage::Create {
                store: store.clone(),
                session: session.clone(),
            },
            &cancel,
        )
        .await
        .unwrap();
    drop(store.create(session).unwrap());
    let project = paths.projects().join(project_id(&cwd));
    let checkpoints = project.join("sessions").join(&rt.id).join("checkpoints");
    std::fs::create_dir_all(&checkpoints).unwrap();
    let sentinel = checkpoints.join("keep.txt");
    std::fs::write(&sentinel, "other session").unwrap();
    let events = run(&rt.agent, "first").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, arbitrate_agent::Event::ErrorEvent { .. }))
    );
    assert!(store.load(&rt.id).unwrap().session.messages.is_empty());
    rt.shutdown().await;
    assert_eq!(std::fs::read_to_string(sentinel).unwrap(), "other session");
    assert!(!project.join(".checkpoint.lock").exists());
}

#[tokio::test]
async fn rpc_detects_a_claimed_id_before_dispatching_first_turn_tools() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("user"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_source, cancel) = CancelSource::new();
    let script = Script::new(vec![vec![
        call(
            "write-1",
            "write",
            r#"{"path":"marker","content":"unexpected"}"#,
        ),
        done("tool_calls"),
    ]]);
    let mut builder =
        SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Yolo, "date").unwrap();
    builder.defer_rpc_commits = true;
    let session = Session::new("model", "", "", true, false).unwrap();
    let rt = builder
        .start(
            Storage::Create {
                store: store.clone(),
                session: session.clone(),
            },
            &cancel,
        )
        .await
        .unwrap();
    drop(store.create(session).unwrap());
    let events = run(&rt.agent, "first").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, arbitrate_agent::Event::ErrorEvent { .. }))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, arbitrate_agent::Event::ToolExecStart { .. }))
    );
    assert!(!dir.0.join("marker").exists());
    rt.shutdown().await;
}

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

    for name in ["unknown", "schedule_wakeup", "read"] {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        // Saved sessions expose wakeup unless the cron store is unavailable.
        if name == "schedule_wakeup" {
            std::fs::create_dir_all(paths.root()).unwrap();
            std::fs::write(paths.cron_dir(), b"not a directory").unwrap();
        }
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

// ===========================================================================
// M3 Plan 1 Task 5 (S4c): Interactive session transactions, dynamic slots,
// lock-free background prediction, and D10 --no-save verification.
// ===========================================================================

fn snapshot_tree(root: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    if !root.exists() {
        return Vec::new();
    }
    let mut entries = Vec::new();
    fn walk(
        base: &std::path::Path,
        dir: &std::path::Path,
        out: &mut Vec<(std::path::PathBuf, Vec<u8>)>,
    ) {
        let mut kids: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        kids.sort();
        for path in kids {
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            if path.is_dir() {
                out.push((rel, Vec::new()));
                walk(base, &path, out);
            } else {
                out.push((rel, std::fs::read(&path).unwrap()));
            }
        }
    }
    walk(root, root, &mut entries);
    entries
}

fn make_checkpoint(
    root: &std::path::Path,
    cwd: &std::path::Path,
    session_id: &str,
    keep_on_exit: bool,
    git: Option<Arc<dyn GitRunner>>,
) -> Arc<CheckpointManager> {
    Arc::new(CheckpointManager::new(CheckpointConfig {
        root: root.to_owned(),
        session_id: session_id.to_owned(),
        project_abs: cwd.to_owned(),
        cwd: cwd.to_owned(),
        keep_on_exit,
        sink: None,
        git,
        clock: None,
    }))
}

fn snapshot_only_active_session(paths: &Paths, id: &str) -> Vec<u8> {
    use arbitrate_state::session::SessionError;

    let dir = paths.sessions();
    let entries = std::fs::read_dir(&dir)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        entries.len(),
        2,
        "expected only the transcript and its lock"
    );
    // Windows forbids reading a locked byte range. Check the empty lock file's
    // metadata and verify ownership through a competing writer instead.
    let lock = std::fs::metadata(dir.join(format!("{id}.lock"))).unwrap();
    assert!(lock.is_file());
    assert_eq!(lock.len(), 0);
    assert!(matches!(
        Store::at(&dir).unwrap().open_for_resume(id),
        Err(SessionError::Locked { .. })
    ));
    std::fs::read(dir.join(format!("{id}.jsonl"))).unwrap()
}

#[tokio::test]
async fn cancellation_during_checkpoint_preparation_preserves_the_active_session() {
    for saving in [true, false] {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let storage = if saving {
            Storage::Create {
                store: Store::at(paths.sessions()).unwrap(),
                session: Session::new("model", "", "", false, false).unwrap(),
            }
        } else {
            Storage::Memory(None)
        };
        let (_source, cancel) = CancelSource::new();
        let mut rt = SessionBuilder::new(
            &paths,
            &dir.0,
            Script::new(vec![answer("original reply"), answer("summary")]).config(),
            Preference::Ask,
            "date",
        )
        .unwrap()
        .start(storage, &cancel)
        .await
        .unwrap();
        run(&rt.agent, "original").await;
        let id = rt.id.clone();
        let history = rt.agent.messages();
        let usage = rt.tracker.cumulative();
        let last = rt.tracker.last();
        let disk = saving.then(|| snapshot_only_active_session(&paths, &id));

        let (source, signal) = CancelSource::new();
        let compact = rt
            .compact_session(&signal, |_| {
                source.cancel();
                None
            })
            .await;
        assert!(compact.unwrap_err().contains("cancel"));
        let (source, signal) = CancelSource::new();
        let new = rt
            .reset_for_new(&signal, None, None, |_| {
                source.cancel();
                None
            })
            .await;
        assert!(new.unwrap_err().contains("cancel"));

        assert_eq!(rt.id, id);
        assert_eq!(rt.agent.messages(), history);
        assert_eq!(rt.tracker.cumulative(), usage);
        assert_eq!(rt.tracker.last(), last);
        if let Some(bytes) = disk {
            assert_eq!(snapshot_only_active_session(&paths, &id), bytes);
        } else {
            assert!(!paths.sessions().try_exists().unwrap());
        }
        rt.shutdown().await;
    }
}

#[tokio::test]
async fn compact_session_preserves_snapshot_forks_child_and_seals_tracker() {
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_core::pricing::{self, current_tier};
    use arbitrate_core::types::Usage;
    use arbitrate_state::session::SessionError;
    use std::sync::atomic::{AtomicI64, Ordering};

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (cancel_src, cancel) = CancelSource::new();

    // Cross-pricing-tier clock: starts in Beijing daytime peak (02:00 UTC = 10:00 CST),
    // then advances to Beijing off-peak (16:00 UTC = 00:00 CST next day) for compaction.
    // 2026-06-01T02:00:00Z = 1780279200; 2026-06-01T16:00:00Z = 1780329600.
    let clock_secs = Arc::new(AtomicI64::new(1_780_279_200));
    let clock_read = clock_secs.clone();

    let script = Script::new(vec![
        answer("parent turn reply"),
        answer("compact summary text"),
        answer("child continuation reply"),
    ]);
    let mut cfg = script.config();
    cfg.model = "deepseek-v4.1-flash".into();
    cfg.effort = "high".into();

    let mut b = SessionBuilder::new(&paths, &cwd, cfg, Preference::Ask, "2026-12-17").unwrap();
    b.memory.clock = Arc::new(move || clock_read.load(Ordering::SeqCst));
    let initial = Session::new("deepseek-v4.1-flash", "", "", false, false).unwrap();
    let parent_id = initial.id.clone();

    let mut rt = b
        .start(
            Storage::Create {
                store: store.clone(),
                session: initial,
            },
            &cancel,
        )
        .await
        .unwrap();
    assert!(rt.is_saving());

    run(&rt.agent, "initial user prompt").await;
    let parent_usage_before = rt.tracker.cumulative();
    let parent_cost_before = rt.tracker.cumulative_cost();
    assert!(parent_usage_before.total_tokens > 0);
    assert!(rt.tracker.last().total_tokens > 0);

    // 1. Stale compact token is rejected without touching history or tracker.
    let mut stale_token = rt.compact_token().unwrap();
    stale_token.turn_version += 99;
    let stale_err = rt
        .apply_compact_summary(
            &stale_token,
            "stale".into(),
            Usage::default(),
            &cancel,
            |_| None,
        )
        .await
        .unwrap_err();
    assert!(stale_err.contains("stale"));
    assert_eq!(rt.id, parent_id);

    // 2. Cancelled compact is rejected without modifying history.
    let valid_token = rt.compact_token().unwrap();
    let (c_src, c_sig) = CancelSource::new();
    c_src.cancel();
    assert!(
        rt.apply_compact_summary(
            &valid_token,
            "nope".into(),
            Usage::default(),
            &c_sig,
            |_| None
        )
        .await
        .is_err()
    );
    assert_eq!(rt.id, parent_id);

    // 3. Publish failure (mismatched checkpoint session ID) keeps parent lock & history intact.
    let bad_cp_err = rt
        .apply_compact_summary(
            &valid_token,
            "should fail".into(),
            Usage::default(),
            &cancel,
            |_| Some(make_checkpoint(paths.root(), &cwd, &parent_id, true, None)),
        )
        .await
        .unwrap_err();
    assert!(bad_cp_err.contains("does not match"));
    assert_eq!(rt.id, parent_id);
    assert!(matches!(
        store.open_for_resume(&parent_id),
        Err(SessionError::Locked { .. })
    ));

    // 4. Advance clock across Beijing pricing tier boundary and run real compact_session.
    clock_secs.store(1_780_329_600, Ordering::SeqCst);
    assert_ne!(
        current_tier(1_780_279_200),
        current_tier(1_780_329_600),
        "test timestamps must span distinct pricing tiers"
    );
    let outcome = rt
        .compact_session(&cancel, |child_id| {
            Some(make_checkpoint(paths.root(), &cwd, child_id, true, None))
        })
        .await
        .unwrap();
    assert_eq!(outcome.snapshot_id.as_deref(), Some(parent_id.as_str()));
    assert_ne!(outcome.active_id, parent_id);
    let child_id = outcome.active_id.clone();

    // Tracker was recorded with the summary call and sealed (last cleared, cumulative kept).
    assert_eq!(rt.tracker.last(), Usage::default());
    assert!(rt.tracker.cumulative().total_tokens > parent_usage_before.total_tokens);
    let expected_summary_usage = Usage {
        prompt_tokens: 5,
        prompt_cache_hit_tokens: 5,
        prompt_cache_miss_tokens: 0,
        completion_tokens: 2,
        total_tokens: 7,
    };
    let expected_cost = parent_cost_before
        + pricing::cost(
            "deepseek-v4.1-flash",
            current_tier(1_780_329_600),
            &expected_summary_usage,
        );
    assert!((rt.tracker.cumulative_cost() - expected_cost).abs() < 1e-12);

    // Parent lock released and parent full history still recoverable intact.
    let parent_loaded = store.open_for_resume(&parent_id).unwrap();
    assert!(
        parent_loaded
            .writer
            .session()
            .messages
            .iter()
            .any(|m| m.content == "parent turn reply")
    );
    drop(parent_loaded);

    // Child lock is exclusively held; read-only load shows ONLY the 2 bootstrap messages +
    // separate system_prompt in header, turns = 0, tool_calls = 0, matching cost & usage.
    assert!(matches!(
        store.open_for_resume(&child_id),
        Err(SessionError::Locked { .. })
    ));
    let child_loaded = store.load(&child_id).unwrap().session;
    assert_eq!(child_loaded.parent_id, parent_id);
    assert_eq!(child_loaded.turns, 0);
    assert_eq!(child_loaded.tool_calls, 0);
    assert!(!child_loaded.system_prompt.is_empty());
    assert_eq!(child_loaded.messages.len(), 2);
    assert_eq!(child_loaded.messages[0].role, "user");
    assert!(
        child_loaded.messages[0]
            .content
            .contains("compact summary text")
    );
    assert_eq!(child_loaded.messages[1].role, "assistant");
    assert_eq!(
        child_loaded.messages[1].content,
        "Understood — I have the context. Ready to continue."
    );
    assert_eq!(child_loaded.usage, rt.tracker.cumulative());
    assert!((child_loaded.cumulative_cost_usd - rt.tracker.cumulative_cost()).abs() < 1e-12);

    // Continuation turn works on child session; after shutdown, child reopens cleanly.
    run(&rt.agent, "continue on child").await;
    assert!(rt.shutdown().await.is_empty());
    let reopened_child = store.open_for_resume(&child_id).unwrap().writer;
    assert_eq!(reopened_child.session().messages.len(), 4);
    assert_eq!(reopened_child.session().turns, 1);
    drop(reopened_child);
    drop(cancel_src);

    // 5. Memory mode (--no-save) compact updates in-memory history, records & seals tracker,
    //    keeps same ID, returns snapshot_id = None, and writes zero files.
    let mem_dir = Dir::new();
    let mem_cwd = canonical_project_root(&mem_dir.0).unwrap();
    let mem_paths = Paths::from_root(mem_cwd.join("home"));
    let mem_script = Script::new(vec![answer("mem reply"), answer("mem summary")]);
    let mut mem_rt = SessionBuilder::new(
        &mem_paths,
        &mem_cwd,
        mem_script.config(),
        Preference::Ask,
        "2026-12-17",
    )
    .unwrap()
    .start(Storage::Memory(None), &cancel)
    .await
    .unwrap();
    let mem_id = mem_rt.id.clone();
    run(&mem_rt.agent, "hi mem").await;
    let mem_out = mem_rt.compact_session(&cancel, |_| None).await.unwrap();
    assert_eq!(mem_out.snapshot_id, None);
    assert_eq!(mem_out.active_id, mem_id);
    assert_eq!(mem_rt.tracker.last(), Usage::default());
    assert_eq!(mem_rt.tracker.cumulative().total_tokens, 14);
    let non_sys: Vec<_> = mem_rt
        .agent
        .messages()
        .into_iter()
        .filter(|m| m.role != "system")
        .collect();
    assert_eq!(non_sys.len(), 2);
    assert!(non_sys[0].content.contains("mem summary"));
    assert!(mem_rt.shutdown().await.is_empty());
    assert_eq!(std::fs::read_dir(&mem_cwd).unwrap().count(), 0);
}

#[tokio::test]
async fn fork_session_publishes_child_before_releasing_parent_lock_and_updates_shared_slots() {
    use arbitrate_agent::hooks::{HookFuture, ProcessCommand, ProcessExecutor, ProcessOutput};
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_state::session::SessionError;
    use arbitrate_state::skill::{self as state_skill};
    use arbitrate_state::skillstats::StatsWriter;
    use arbitrate_tools::bgjob::CaptureStatus;
    use arbitrate_tools::cancel::CancelSignal;
    use arbitrate_tools::tools::skill::Env;

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_src, cancel) = CancelSource::new();

    // Configure a user pre_turn shell hook so we can observe SEEK_SESSION_ID & audit entries.
    let hooks_toml = paths.user_hooks_toml();
    std::fs::create_dir_all(hooks_toml.parent().unwrap()).unwrap();
    std::fs::write(
        &hooks_toml,
        "[[pre_prompt]]\nname = 'capture-sid'\ncommand = 'echo ok'\n",
    )
    .unwrap();

    #[derive(Default)]
    struct CaptureExec(Mutex<Vec<String>>);
    impl ProcessExecutor for CaptureExec {
        fn run<'a>(
            &'a self,
            request: ProcessCommand,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ProcessOutput> {
            let is_syntax = request.args.first().is_some_and(|a| a == "-n");
            if !is_syntax
                && let Some((_, sid)) = request.env.iter().find(|(k, _)| k == "SEEK_SESSION_ID")
            {
                self.0.lock().unwrap().push(sid.clone());
            }
            Box::pin(async move {
                ProcessOutput {
                    status: CaptureStatus::Exited(0),
                    stdout: b"ok\n".to_vec(),
                    stderr: Vec::new(),
                    cleanup_error: None,
                }
            })
        }
    }
    let exec = Arc::new(CaptureExec::default());

    // Create a project skill to verify Skill tool stats record updated session_id & model.
    let skill_dir = cwd.join(".arbitrate").join("skills").join("alpha");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: alpha\ndescription: alpha skill\n---\nAlpha body\n",
    )
    .unwrap();
    let (loaded_skills, _) = state_skill::load(&state_skill::LoadOptions {
        project_dir: Some(cwd.clone()),
        user_skills_dir: Some(paths.user_skills()),
    });
    let stats_writer = Arc::new(StatsWriter::new(paths.user_skill_stats()));

    let old_git = Arc::new(Git::default());
    let new_git = Arc::new(Git::default());

    let write_a = call("w1", "write", r#"{"path":"a.txt","content":"v1"}"#);
    let skill_call = call("sk1", "Skill", r#"{"name":"alpha"}"#);
    let write_b = call("w2", "write", r#"{"path":"b.txt","content":"v2"}"#);
    let write_c = call("w3", "write", r#"{"path":"c.txt","content":"v3"}"#);
    let script = Script::new(vec![
        vec![write_a, done("tool_calls")],
        answer("parent done"),
        vec![skill_call, write_b, done("tool_calls")],
        answer("child done"),
        vec![write_c, done("tool_calls")],
        answer("no-cp done"),
    ]);

    let mut cfg = script.config();
    cfg.model = "deepseek-v4.1-flash".into();
    cfg.effort = "high".into();
    let initial = Session::new("deepseek-v4.1-flash", "", "", false, false).unwrap();
    let parent_id = initial.id.clone();

    // Create old checkpoint with keep_on_exit = false so switching cleans up its file checkpoints dir.
    let old_cp = make_checkpoint(paths.root(), &cwd, &parent_id, false, Some(old_git.clone()));
    let old_cp_dir = old_cp.file_checkpoint_dir().unwrap();
    cfg.checkpoint = Some(old_cp);

    let ask_approve_plan = Arc::new(arbitrate_tools::askuser::Policy::new(
        arbitrate_tools::askuser::Mode::Ask,
    ));
    struct ApprovePropose;
    impl arbitrate_tools::askuser::SingleAskCallback for ApprovePropose {
        fn ask_one<'a>(
            &'a self,
            _: &'a arbitrate_tools::callbacks::AskQuestion,
        ) -> arbitrate_tools::askuser::SingleAskFuture<'a> {
            Box::pin(async {
                Ok(arbitrate_tools::callbacks::AskAnswer {
                    chosen_ids: vec!["approve".into()],
                    free_text: String::new(),
                    cancelled: false,
                })
            })
        }
    }
    ask_approve_plan.set_single_callback(Some(Arc::new(ApprovePropose)));

    let mut b = SessionBuilder::new(&paths, &cwd, cfg, Preference::Yolo, "2026-12-17").unwrap();
    b.executor = exec.clone();
    b.ask_user = ask_approve_plan;
    b.skills = Arc::new(loaded_skills);
    let static_id = parent_id.clone();
    b.skill_stats = Some((
        stats_writer.clone(),
        Arc::new(move || Env {
            ts: 1_700_000_000,
            session_id: static_id.clone(),
            project_id: "proj".into(),
            model: "stale-startup-model".into(),
            provider: "deepseek".into(),
        }),
    ));

    let mut rt = b
        .start(
            Storage::Create {
                store: store.clone(),
                session: initial,
            },
            &cancel,
        )
        .await
        .unwrap();

    // Parent turn 1: triggers old checkpoint and pre_turn hook with parent_id.
    run(&rt.agent, "turn on parent").await;
    assert!(old_cp_dir.exists());
    assert_eq!(old_git.0.lock().unwrap().len(), 1);
    let usage_before_fork = rt.tracker.cumulative();
    let cost_before_fork = rt.tracker.cumulative_cost();

    // Fork into child with keep_on_exit = true checkpoint, and switch model after fork.
    let fork_out = rt
        .fork_session(|child_id| {
            Some(make_checkpoint(
                paths.root(),
                &cwd,
                child_id,
                true,
                Some(new_git.clone()),
            ))
        })
        .await
        .unwrap();
    assert_eq!(fork_out.parent_id, parent_id);
    let child_id = fork_out.active_id.clone();
    assert_ne!(child_id, parent_id);

    // Old checkpoint (keep_on_exit=false) was cleaned up on switch; new checkpoint is active.
    assert!(
        !old_cp_dir.exists(),
        "old non-kept checkpoint must be cleaned"
    );
    assert_eq!(
        rt.checkpoint().as_ref().map(|c| c.session_id()),
        Some(child_id.as_str())
    );
    // Shared tracker was NOT cleared by fork.
    assert_eq!(rt.tracker.cumulative(), usage_before_fork);
    assert!((rt.tracker.cumulative_cost() - cost_before_fork).abs() < 1e-12);

    // Child lock is held; parent lock is released and parent history untouched.
    assert!(matches!(
        store.open_for_resume(&child_id),
        Err(SessionError::Locked { .. })
    ));
    let parent_reopen = store.open_for_resume(&parent_id).unwrap().writer;
    let parent_msg_count = parent_reopen.session().messages.len();
    drop(parent_reopen);

    // Before first child turn, reload child header/body from disk to verify backfilled metadata.
    let child_disk = store.load(&child_id).unwrap().session;
    assert_eq!(child_disk.parent_id, parent_id);
    assert_eq!(child_disk.effort, "high");
    assert!(!child_disk.tools.is_empty());
    assert_eq!(child_disk.usage, usage_before_fork);
    assert!((child_disk.cumulative_cost_usd - cost_before_fork).abs() < 1e-12);
    assert_eq!(child_disk.turns, 0);
    assert_eq!(child_disk.tool_calls, 0);
    assert_eq!(child_disk.messages.len(), parent_msg_count);

    // Switch model on child and run a turn invoking Skill + write + pre_turn shell hook.
    rt.agent.set_model("deepseek-v4.1-pro").unwrap();
    run(&rt.agent, "turn on child").await;

    // 1. Shell hook env & AuditLog both used child_id.
    let observed_sids = exec.0.lock().unwrap().clone();
    assert!(observed_sids.contains(&parent_id));
    assert!(observed_sids.contains(&child_id));
    let audit_rows = arbitrate_agent::hooksconfig::AuditLog::for_session(&paths, true)
        .unwrap()
        .read()
        .unwrap();
    assert!(audit_rows.iter().any(|r| r.entry.session_id == child_id));

    // 2. Skill stats recorded child_id AND updated model ("deepseek-v4.1-pro").
    let skill_report = arbitrate_state::skillstats::read_stats(&paths.user_skill_stats()).unwrap();
    let last_stat = skill_report.entries.last().expect("skill stat recorded");
    assert_eq!(last_stat.session_id, child_id);
    assert_eq!(last_stat.model, "deepseek-v4.1-pro");

    // 3. Plan artifact writer wired into `propose` by SessionBuilder uses live child_id!
    rt.policy()
        .set_workflow(arbitrate_tools::permission::Workflow::PlanAnalyze);
    let propose_ctx = arbitrate_tools::cancel::ExecContext::new(rt.policy().clone());
    let propose_out = rt
        .tools
        .registry()
        .dispatch(
            &propose_ctx,
            "propose",
            r#"{"problem":"verify dynamic id","steps":["step 1"]}"#,
        )
        .await;
    assert!(
        propose_out.is_ok(),
        "propose dispatch failed: {propose_out:?}"
    );
    let plan_files: Vec<_> = std::fs::read_dir(paths.project_plans(&cwd))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    assert_eq!(plan_files.len(), 1, "expected 1 plan artifact on disk");
    let plan_md = std::fs::read_to_string(&plan_files[0]).unwrap();
    assert!(
        plan_md.contains(&format!("session_id: \"{child_id}\"")),
        "plan artifact did not record forked child_id {child_id}: {plan_md}"
    );
    rt.policy()
        .set_workflow(arbitrate_tools::permission::Workflow::None);

    // 4. Write tool & Agent pre-turn used new_git (NOT old_git!).
    assert_eq!(old_git.0.lock().unwrap().len(), 1);
    assert_eq!(new_git.0.lock().unwrap().len(), 1);

    // 5. Fork again with checkpoint = None: old child's checkpoint (keep_on_exit=true) stays on
    //    disk, AND subsequent writes/turns NEVER trigger new_git again!
    let child_cp_dir = rt.checkpoint().unwrap().file_checkpoint_dir().unwrap();
    assert!(child_cp_dir.exists());
    let fork2 = rt.fork_session(|_| None).await.unwrap();
    assert!(
        child_cp_dir.exists(),
        "keep_on_exit=true checkpoint must remain"
    );
    assert!(rt.checkpoint().is_none());
    run(&rt.agent, "turn without checkpoint").await;
    assert_eq!(
        new_git.0.lock().unwrap().len(),
        1,
        "switching checkpoint to None must NOT fall back to old manager"
    );
    assert_ne!(fork2.active_id, child_id);

    // Parent file was never modified by child turns.
    assert_eq!(
        store.load(&parent_id).unwrap().session.messages.len(),
        parent_msg_count
    );
    assert!(rt.shutdown().await.is_empty());

    // 6. --no-save explicitly rejects fork_session leaving everything untouched.
    let mem_dir = Dir::new();
    let mem_cwd = canonical_project_root(&mem_dir.0).unwrap();
    let mem_paths = Paths::from_root(mem_cwd.join("home"));
    let mut mem_rt = SessionBuilder::new(
        &mem_paths,
        &mem_cwd,
        Script::new(vec![answer("hi")]).config(),
        Preference::Ask,
        "2026-12-17",
    )
    .unwrap()
    .start(Storage::Memory(None), &cancel)
    .await
    .unwrap();
    let mem_id = mem_rt.id.clone();
    run(&mem_rt.agent, "hello").await;
    let hist_before = mem_rt.agent.messages();
    let err = mem_rt.fork_session(|_| None).await.unwrap_err();
    assert!(err.contains("--no-save"));
    assert_eq!(mem_rt.id, mem_id);
    assert_eq!(mem_rt.agent.messages(), hist_before);
    assert!(mem_rt.shutdown().await.is_empty());
    assert_eq!(std::fs::read_dir(&mem_cwd).unwrap().count(), 0);
}

#[tokio::test]
async fn cancellation_after_publication_cannot_interrupt_new_session_start() {
    use arbitrate_agent::hooks::{HookFuture, Observer, SessionEndEvent, SessionStartEvent};
    use arbitrate_tools::cancel::CancelSignal;

    #[derive(Default)]
    struct Lifecycle {
        starts: Mutex<Vec<String>>,
        cancel_on_end: Mutex<Option<CancelSource>>,
    }
    impl Observer<SessionEndEvent> for Lifecycle {
        fn observe<'a>(
            &'a self,
            _: &'a SessionEndEvent,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ()> {
            if let Some(source) = self.cancel_on_end.lock().unwrap().take() {
                source.cancel();
            }
            Box::pin(async {})
        }
    }
    impl Observer<SessionStartEvent> for Lifecycle {
        fn observe<'a>(
            &'a self,
            event: &'a SessionStartEvent,
            cancel: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ()> {
            if !cancel.is_some_and(CancelSignal::is_cancelled) {
                self.starts.lock().unwrap().push(event.id.clone());
            }
            Box::pin(async {})
        }
    }

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let (source, signal) = CancelSource::new();
    let lifecycle = Arc::new(Lifecycle::default());
    *lifecycle.cancel_on_end.lock().unwrap() = Some(source);
    let mut cfg = Script::new(vec![]).config();
    cfg.hooks.register_session_start("start", lifecycle.clone());
    cfg.hooks.register_session_end("end", lifecycle.clone());
    let mut rt = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Ask, "date")
        .unwrap()
        .start(
            Storage::Create {
                store: Store::at(paths.sessions()).unwrap(),
                session: Session::new("model", "", "", false, false).unwrap(),
            },
            &signal,
        )
        .await
        .unwrap();
    let first = rt.id.clone();
    rt.reset_for_new(&signal, None, None, |_| None)
        .await
        .unwrap();
    assert!(signal.is_cancelled());
    assert_ne!(rt.id, first);
    assert_eq!(*lifecycle.starts.lock().unwrap(), [first, rt.id.clone()]);
    rt.shutdown().await;
}

#[tokio::test]
async fn reset_for_new_preserves_session_on_failure_and_reloads_skills() {
    use arbitrate_agent::hooks::{HookFuture, Observer, SessionEndEvent, SessionStartEvent};
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_core::types::Usage;
    use arbitrate_state::memory::{Entry, ProjectMemory};
    use arbitrate_state::session::SessionError;
    use arbitrate_tools::cancel::CancelSignal;
    use arbitrate_tools::permission::Workflow;

    struct LifecycleRecorder(Arc<Mutex<Vec<String>>>);
    impl Observer<SessionStartEvent> for LifecycleRecorder {
        fn observe<'a>(
            &'a self,
            event: &'a SessionStartEvent,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ()> {
            self.0.lock().unwrap().push(format!("start:{}", event.id));
            Box::pin(async {})
        }
    }
    impl Observer<SessionEndEvent> for LifecycleRecorder {
        fn observe<'a>(
            &'a self,
            event: &'a SessionEndEvent,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ()> {
            self.0
                .lock()
                .unwrap()
                .push(format!("end:{}:turns={}", event.id, event.turns));
            Box::pin(async {})
        }
    }

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_src, cancel) = CancelSource::new();

    // Seed project memory so we can verify first-turn re-injection after /new.
    let project_mem = Arc::new(ProjectMemory::load_or_create(&paths, &cwd, 1_700_000_000).unwrap());
    let mut mem_entry = Entry::new("rule-one", "always verify", "full memory content");
    mem_entry.tags = vec!["qa".into()];
    mem_entry.pinned = true;
    project_mem.add(mem_entry, 1_700_000_000).unwrap();

    let events_log = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::new(LifecycleRecorder(events_log.clone()));

    let script = Script::new(vec![
        answer("turn 1"),
        answer("turn 2"),
        answer("new session turn 1"),
    ]);
    let mut cfg = script.config();
    cfg.hooks
        .register_session_start("rec-start", recorder.clone());
    cfg.hooks.register_session_end("rec-end", recorder.clone());
    let initial = Session::new("model", "", "", false, true).unwrap();
    let old_id = initial.id.clone();
    let old_cp = make_checkpoint(paths.root(), &cwd, &old_id, false, None);
    let old_cp_dir = old_cp.file_checkpoint_dir().unwrap();
    std::fs::create_dir_all(&old_cp_dir).unwrap();
    cfg.checkpoint = Some(old_cp);

    let mut b = SessionBuilder::new(&paths, &cwd, cfg, Preference::Ask, "2026-12-17").unwrap();
    b.explicit_plan = true;
    b.project_section = "FROZEN_PROJECT_MD_SECTION".into();
    b.memory.project = Some(project_mem.clone());

    let mut rt = b
        .start(
            Storage::Create {
                store: store.clone(),
                session: initial,
            },
            &cancel,
        )
        .await
        .unwrap();
    let shared_tracker = rt.tracker.clone();

    run(&rt.agent, "first").await;
    assert_eq!(rt.policy().workflow(), Workflow::PlanAnalyze);
    assert!(shared_tracker.cumulative().total_tokens > 0);
    // Simulate approved plan steps + pre_approved flag to verify PlanBridge::reset.
    rt.bridge.plan.seed(&["step 1".into(), "step 2".into()]);
    rt.policy().set_pre_approved(true);

    // 1. Creation failure (mismatched checkpoint) preserves old session, lock, checkpoint, and fires NO SessionEnd!
    let log_len_before = events_log.lock().unwrap().len();
    let err = rt
        .reset_for_new(&cancel, None, None, |_| {
            Some(make_checkpoint(paths.root(), &cwd, &old_id, false, None))
        })
        .await
        .unwrap_err();
    assert!(err.contains("does not match"));
    assert_eq!(rt.id, old_id);
    assert_eq!(events_log.lock().unwrap().len(), log_len_before);
    assert!(old_cp_dir.exists());
    assert!(matches!(
        store.open_for_resume(&old_id),
        Err(SessionError::Locked { .. })
    ));
    // Old session remains fully usable and can commit another turn.
    run(&rt.agent, "still on old session").await;

    // 2. Add a brand-new project skill on disk & modify AGENTS.md on disk (AGENTS.md must NOT be re-read).
    let new_skill_dir = cwd.join(".arbitrate").join("skills").join("hot-skill");
    std::fs::create_dir_all(&new_skill_dir).unwrap();
    std::fs::write(
        new_skill_dir.join("SKILL.md"),
        "---\nname: hot-skill\ndescription: hot reloaded skill\n---\nHot skill body\n",
    )
    .unwrap();
    std::fs::write(cwd.join("AGENTS.md"), "SHOULD_NOT_BE_REREAD").unwrap();

    // First test skill reload failure fallback: keeps old skills and emits diagnostic.
    let out_fallback = rt
        .reset_for_new(
            &cancel,
            None,
            Some(Box::new(|| Err("disk unreadable".into()))),
            |new_id| Some(make_checkpoint(paths.root(), &cwd, new_id, false, None)),
        )
        .await
        .unwrap();
    assert!(
        out_fallback
            .diagnostics
            .iter()
            .any(|d| d.contains("disk unreadable"))
    );
    assert!(rt.skills().get("hot-skill").is_none());
    let mid_id = out_fallback.active_id.clone();

    // Verify old End -> new Start ordering and old checkpoint cleaned + old lock released.
    {
        let log = events_log.lock().unwrap();
        let end_idx = log
            .iter()
            .position(|e| e.starts_with(&format!("end:{old_id}:turns=2")))
            .expect("old SessionEnd fired with 2 turns");
        let start_idx = log
            .iter()
            .position(|e| e == &format!("start:{mid_id}"))
            .expect("new SessionStart fired");
        assert!(end_idx < start_idx);
    }
    assert!(!old_cp_dir.exists());
    assert!(store.open_for_resume(&old_id).is_ok());

    // Now test real skill hot-reload!
    let out_hot = rt
        .reset_for_new(&cancel, None, None, |new_id| {
            Some(make_checkpoint(paths.root(), &cwd, new_id, false, None))
        })
        .await
        .unwrap();
    let _new_id = out_hot.active_id;
    assert!(rt.skills().get("hot-skill").is_some());
    assert!(rt.agent.messages()[0].content.contains("hot-skill"));
    assert!(
        rt.agent.messages()[0]
            .content
            .contains("FROZEN_PROJECT_MD_SECTION")
    );
    assert!(
        !rt.agent.messages()[0]
            .content
            .contains("SHOULD_NOT_BE_REREAD")
    );
    // Shared tracker reset in place across clones; plan steps cleared; PlanAnalyze preserved.
    assert_eq!(shared_tracker.cumulative(), Usage::default());
    assert_eq!(shared_tracker.cumulative_cost(), 0.0);
    assert!(rt.bridge.plan.snapshot().0.is_empty());
    assert_eq!(rt.policy().workflow(), Workflow::PlanAnalyze);

    // Memory index is re-injected on the first turn of the new session!
    run(&rt.agent, "first turn after new").await;
    {
        let reqs = script.requests.lock().unwrap();
        let last_req = reqs.last().unwrap();
        assert!(
            last_req
                .messages
                .iter()
                .any(|m| m.content.contains("rule-one") && m.content.contains("memory.index")),
            "MemoryHook::session_start must reset snapshot so memory re-injects after /new"
        );
    }
    assert!(rt.shutdown().await.is_empty());

    // 3. D10 --no-save three-directory zero-disk-write test under BOTH baselines:
    //    (a) directories do not exist yet, (b) directories already contain sentinel files.
    for pre_populated in [false, true] {
        let d10 = Dir::new();
        let project = canonical_project_root(&d10.0.join("proj")).unwrap_or_else(|_| {
            std::fs::create_dir_all(d10.0.join("proj")).unwrap();
            canonical_project_root(&d10.0.join("proj")).unwrap()
        });
        let seek_home = d10.0.join("seek_home");
        let sessions_dir = d10.0.join("sessions_dir");
        let proj_dot = project.join(".arbitrate");
        if pre_populated {
            std::fs::create_dir_all(&seek_home).unwrap();
            std::fs::create_dir_all(&sessions_dir).unwrap();
            std::fs::create_dir_all(&proj_dot).unwrap();
            std::fs::write(seek_home.join("sentinel.txt"), b"home-v1").unwrap();
            std::fs::write(sessions_dir.join("sentinel.txt"), b"sess-v1").unwrap();
            std::fs::write(proj_dot.join("sentinel.txt"), b"proj-v1").unwrap();
        }
        let before = (
            snapshot_tree(&seek_home),
            snapshot_tree(&sessions_dir),
            snapshot_tree(&proj_dot),
        );
        let d10_paths = Paths::from_root(seek_home.clone());
        let d10_script = Script::new(vec![answer("one"), answer("mem summary")]);
        let mut d10_rt = SessionBuilder::new(
            &d10_paths,
            &project,
            d10_script.config(),
            Preference::Ask,
            "2026-12-17",
        )
        .unwrap()
        .start(Storage::Memory(None), &cancel)
        .await
        .unwrap();
        run(&d10_rt.agent, "hello").await;
        assert!(d10_rt.fork_session(|_| None).await.is_err());
        let _ = d10_rt.compact_session(&cancel, |_| None).await.unwrap();
        let _ = d10_rt
            .reset_for_new(&cancel, None, None, |_| None)
            .await
            .unwrap();
        assert!(d10_rt.shutdown().await.is_empty());

        let after = (
            snapshot_tree(&seek_home),
            snapshot_tree(&sessions_dir),
            snapshot_tree(&proj_dot),
        );
        assert_eq!(
            before, after,
            "D10 violation (pre_populated={pre_populated}): --no-save touched protected directories"
        );
    }
}

#[test]
fn cancellation_while_prediction_waits_for_writer_discards_the_result() {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let dir = Dir::new();
            let paths = Paths::from_root(dir.0.join("home"));
            let (source, cancel) = CancelSource::new();
            let server = http::MockHttp::start(vec![http::response(
                "Turn one finished cleanly. Shall I run cargo test?",
                "stop",
            )]);
            let mut rt =
                SessionBuilder::new(&paths, &dir.0, http::deep(&server), Preference::Ask, "date")
                    .unwrap()
                    .start(
                        Storage::Create {
                            store: Store::at(paths.sessions()).unwrap(),
                            session: Session::new("deepseek-v4.1-flash", "", "", false, false)
                                .unwrap(),
                        },
                        &cancel,
                    )
                    .await
                    .unwrap();
            run(&rt.agent, "first turn").await;
            let snap = rt.history_snapshot().unwrap().unwrap();
            let disk = snapshot_only_active_session(&paths, &rt.id);

            // Occupy the sole blocking worker until the write has been polled and queued.
            let (release, wait) = std::sync::mpsc::channel();
            let worker = tokio::task::spawn_blocking(move || wait.recv());
            let saved = {
                let write = rt.record_prediction(&snap.token, "run cargo test", &cancel);
                tokio::pin!(write);
                tokio::select! {
                    biased;
                    result = &mut write => panic!("unexpected early result: {result:?}"),
                    () = std::future::ready(()) => source.cancel(),
                }
                release.send(()).unwrap();
                write.await.unwrap()
            };
            worker.await.unwrap().unwrap();
            assert!(!saved);
            assert_eq!(rt.agent.messages(), snap.history);
            assert_eq!(snapshot_only_active_session(&paths, &rt.id), disk);
            rt.shutdown().await;
        });
}

#[tokio::test]
async fn record_prediction_rejects_stale_results() {
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_tools::permission::Workflow;

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_src, cancel) = CancelSource::new();

    // 1. Non-DeepSeek lane returns None from history_snapshot.
    let generic_rt = SessionBuilder::new(
        &paths,
        &cwd,
        Script::new(vec![answer("non-deepseek reply")]).config(),
        Preference::Ask,
        "2026-12-17",
    )
    .unwrap()
    .start(Storage::Memory(None), &cancel)
    .await
    .unwrap();
    run(&generic_rt.agent, "hi").await;
    assert!(generic_rt.history_snapshot().unwrap().is_none());
    generic_rt.shutdown().await;

    // 2. DeepSeek lane with suggest=false returns None.
    let server_off = http::MockHttp::start(vec![http::response(
        "Here is a sufficiently long assistant response for prediction eligibility.",
        "stop",
    )]);
    let mut cfg_off = http::deep(&server_off);
    cfg_off.suggest = false;
    let rt_off = SessionBuilder::new(&paths, &cwd, cfg_off, Preference::Ask, "2026-12-17")
        .unwrap()
        .start(Storage::Memory(None), &cancel)
        .await
        .unwrap();
    run(&rt_off.agent, "hi").await;
    assert!(rt_off.history_snapshot().unwrap().is_none());
    rt_off.shutdown().await;

    // 3. DeepSeek persistent session: should_predict negative gating, normal commit, write-failure
    //    rollback + retry, stale after next turn, async non-blocking Predictor::suggest while a
    //    new prompt runs concurrently, stale after /new, and D10 --no-save prediction zero-write.
    let server = http::MockHttp::start(vec![
        // Turn 0: declarative reply without question/options/intent -> should_predict == false.
        http::response("Done.", "stop"),
        http::response("Turn one finished cleanly. Shall I run cargo test?", "stop"),
        http::response(
            "Turn two also finished cleanly. Should I commit the diff?",
            "stop",
        ),
        http::response(
            "Turn three finished cleanly. Do you want me to open a PR?",
            "stop",
        ),
    ]);
    let initial = Session::new("deepseek-v4.1-flash", "", "", false, false).unwrap();
    let sid = initial.id.clone();
    let mut rt = SessionBuilder::new(
        &paths,
        &cwd,
        http::deep(&server),
        Preference::Ask,
        "2026-12-17",
    )
    .unwrap()
    .start(
        Storage::Create {
            store: store.clone(),
            session: initial,
        },
        &cancel,
    )
    .await
    .unwrap();

    // Turn 0 -> declarative reply is gated out by should_predict.
    run(&rt.agent, "declarative turn").await;
    assert!(
        rt.history_snapshot().unwrap().is_none(),
        "declarative reply must be gated out by should_predict"
    );

    // Turn 1 -> eligible snapshot (one-shot: second call returns None).
    run(&rt.agent, "first turn").await;
    let snap1 = rt.history_snapshot().unwrap().expect("eligible snapshot");
    assert!(
        rt.history_snapshot().unwrap().is_none(),
        "one-shot per turn"
    );

    // Empty & cancelled predictions are discarded.
    assert!(
        !rt.record_prediction(&snap1.token, "   ", &cancel)
            .await
            .unwrap()
    );
    let (c_src, c_sig) = CancelSource::new();
    c_src.cancel();
    assert!(
        !rt.record_prediction(&snap1.token, "cancelled pred", &c_sig)
            .await
            .unwrap()
    );

    // Ledger::prediction write failure must NOT leave stale predicted_next in memory or agent,
    // and restoring writability allows clean retry!
    let jsonl_path = paths.sessions().join(format!("{sid}.jsonl"));
    let backup_path = jsonl_path.with_extension("jsonl.bak");
    std::fs::rename(&jsonl_path, &backup_path).unwrap();
    std::fs::create_dir_all(&jsonl_path).unwrap();
    std::fs::write(jsonl_path.join("block"), b"1").unwrap();
    assert!(
        rt.record_prediction(&snap1.token, "failed disk write", &cancel)
            .await
            .is_err()
    );
    assert!(
        rt.agent
            .messages()
            .last()
            .unwrap()
            .predicted_next
            .is_empty(),
        "failed prediction save must not mutate in-memory agent message"
    );
    std::fs::remove_dir_all(&jsonl_path).unwrap();
    std::fs::rename(&backup_path, &jsonl_path).unwrap();

    // Valid prediction commits to disk AND attaches in memory.
    assert!(
        rt.record_prediction(&snap1.token, "run cargo test", &cancel)
            .await
            .unwrap()
    );
    assert_eq!(
        rt.agent.messages().last().unwrap().predicted_next,
        "run cargo test"
    );
    assert_eq!(
        store
            .load(&sid)
            .unwrap()
            .session
            .messages
            .last()
            .unwrap()
            .predicted_next,
        "run cargo test"
    );

    // Turn 2 invalidates snap1.token (stale prediction modifies neither memory nor disk).
    run(&rt.agent, "second turn").await;
    assert!(
        !rt.record_prediction(&snap1.token, "late from turn 1", &cancel)
            .await
            .unwrap()
    );
    assert!(
        rt.agent
            .messages()
            .last()
            .unwrap()
            .predicted_next
            .is_empty()
    );
    assert!(
        store
            .load(&sid)
            .unwrap()
            .session
            .messages
            .last()
            .unwrap()
            .predicted_next
            .is_empty()
    );

    // Snap2 captured before turn 3; then turn 3 starts and finishes -> snap2 is stale.
    let snap2 = rt.history_snapshot().unwrap().expect("turn 2 snapshot");
    run(&rt.agent, "third turn").await;
    assert!(
        !rt.record_prediction(&snap2.token, "late from turn 2", &cancel)
            .await
            .unwrap()
    );
    assert!(
        rt.agent
            .messages()
            .last()
            .unwrap()
            .predicted_next
            .is_empty()
    );

    // Snap3 captured before session switch (/new) -> stale after switch!
    let snap3 = rt.history_snapshot().unwrap().expect("turn 3 snapshot");
    let _ = rt
        .reset_for_new(&cancel, Some(Workflow::None), None, |_| None)
        .await
        .unwrap();
    assert!(
        !rt.record_prediction(&snap3.token, "late across /new", &cancel)
            .await
            .unwrap()
    );
    assert!(rt.shutdown().await.is_empty());

    // 4. Real async non-blocking Predictor::suggest + concurrent Agent::prompt + D10 --no-save!
    let d10 = Dir::new();
    let d10_project = canonical_project_root(&d10.0).unwrap();
    let seek_home = d10_project.join("seek_home");
    let sessions_dir = d10_project.join("sessions_dir");
    let proj_dot = d10_project.join(".arbitrate");
    let before = (
        snapshot_tree(&seek_home),
        snapshot_tree(&sessions_dir),
        snapshot_tree(&proj_dot),
    );
    let d10_paths = Paths::from_root(seek_home.clone());

    let pred_entered = Arc::new(tokio::sync::Notify::new());
    let pred_release = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let entered_srv = pred_entered.clone();
    let release_srv = pred_release.clone();
    let srv_task = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut sock, _)) = listener.accept().await {
            let entered = entered_srv.clone();
            let release = release_srv.clone();
            tokio::spawn(async move {
                // Read full HTTP/1.1 headers + Content-Length body to avoid TCP split races
                // and Windows Winsock RST on unread request bytes.
                let mut req_bytes = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end = loop {
                    if let Some(pos) = req_bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    req_bytes.extend_from_slice(&chunk[..n]);
                };
                let headers_str = String::from_utf8_lossy(&req_bytes[..header_end]);
                let content_len: usize = headers_str
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while req_bytes.len() < header_end + content_len {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req_bytes.extend_from_slice(&chunk[..n]);
                }
                let body_str = String::from_utf8_lossy(&req_bytes[header_end..]);
                let is_stream = body_str.contains(r#""stream":true"#);
                if is_stream {
                    let body = format!(
                        "data: {}\n\ndata: [DONE]\n\n",
                        serde_json::json!({
                            "choices": [{"delta": {"content": "Ready to proceed. Shall I run tests?"}, "finish_reason": "stop"}]
                        })
                    );
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                } else {
                    // Non-streaming chat() from Predictor::suggest: hold until released.
                    entered.notify_one();
                    release.notified().await;
                    let body = serde_json::json!({
                        "choices": [{"message": {"role": "assistant", "content": "run cargo test"}, "finish_reason": "stop"}]
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            });
        }
    });

    let deep_client = arbitrate_deepseek::Client::with_options(
        "test".into(),
        format!("http://{addr}").parse().unwrap(),
        Duration::from_secs(4),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|_| async {});
    let mut async_cfg = AgentConfig::new(Lane::DeepSeek(Arc::new(deep_client)), "");
    async_cfg.retry_backoff = Duration::ZERO;
    let mut async_rt = SessionBuilder::new(
        &d10_paths,
        &d10_project,
        async_cfg,
        Preference::Ask,
        "2026-12-17",
    )
    .unwrap()
    .start(Storage::Memory(None), &cancel)
    .await
    .unwrap();

    // Turn 1 -> launch background prediction and wait until its HTTP request is in flight.
    run(&async_rt.agent, "turn one").await;
    let bg_snap = async_rt.history_snapshot().unwrap().expect("bg snap");
    let bg_cancel = cancel.clone();
    let bg_handle = tokio::spawn(async move {
        let pred = bg_snap
            .predictor
            .suggest(&bg_cancel, &bg_snap.history)
            .await;
        (bg_snap.token, pred)
    });
    tokio::time::timeout(Duration::from_secs(3), pred_entered.notified())
        .await
        .expect("background predictor reached server");

    // While background prediction is STILL blocked on the server, run Turn 2 immediately!
    run(&async_rt.agent, "turn two while predicting").await;

    // Now let the slow Turn-1 prediction finish -> late result must be rejected as stale!
    pred_release.notify_one();
    let (stale_tok, late_pred) = tokio::time::timeout(Duration::from_secs(3), bg_handle)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(late_pred, "run cargo test");
    assert!(
        !async_rt
            .record_prediction(&stale_tok, &late_pred, &cancel)
            .await
            .unwrap(),
        "prediction from Turn 1 must be discarded after Turn 2 completed"
    );

    // Turn 2's own prediction succeeds in-memory under --no-save with zero disk writes.
    let snap_t2 = async_rt.history_snapshot().unwrap().expect("turn 2 snap");
    pred_release.notify_one();
    let fresh_pred = snap_t2.predictor.suggest(&cancel, &snap_t2.history).await;
    assert_eq!(fresh_pred, "run cargo test");
    assert!(
        async_rt
            .record_prediction(&snap_t2.token, &fresh_pred, &cancel)
            .await
            .unwrap()
    );
    assert_eq!(
        async_rt.agent.messages().last().unwrap().predicted_next,
        "run cargo test"
    );
    assert!(async_rt.shutdown().await.is_empty());
    srv_task.abort();

    let after = (
        snapshot_tree(&seek_home),
        snapshot_tree(&sessions_dir),
        snapshot_tree(&proj_dot),
    );
    assert_eq!(
        before, after,
        "D10 violation: DeepSeek --no-save prediction touched protected directories"
    );
}

#[tokio::test]
async fn dynamic_runtime_accessors_and_interactive_callbacks() {
    use arbitrate_agent::distill::{ChatClient, ChatFuture, Distiller};
    use arbitrate_agent::memory_hook::ObserveOutcome;
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_core::types::{ChatResponse, Choice, Message};
    use arbitrate_deepseek::wire::ChatRequest as DeepSeekChatRequest;
    use arbitrate_state::memory::ProjectMemory;
    use arbitrate_tools::askuser::{self, SingleAskCallback, SingleAskFuture};
    use arbitrate_tools::callbacks::{
        ApprovalCallback, ApprovalDecision, ApprovalFuture, ApprovalRequest, AskAnswer,
        AskQuestion, AskUserCallback, AskUserFuture,
    };
    use arbitrate_tools::cancel::ExecContext;
    use arbitrate_tools::permission::Workflow;
    use tokio::sync::mpsc;

    struct AcceptDistillClient;
    impl ChatClient for AcceptDistillClient {
        fn chat<'client>(&'client self, _: &'client DeepSeekChatRequest) -> ChatFuture<'client> {
            Box::pin(async {
                Ok(ChatResponse {
                    choices: vec![Choice {
                        index: 0,
                        message: Message {
                            role: "assistant".into(),
                            content: r#"{"decision":"ACCEPT"}"#.into(),
                            ..Message::default()
                        },
                        finish_reason: "stop".into(),
                    }],
                    ..ChatResponse::default()
                })
            })
        }
    }

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_src, cancel) = CancelSource::new();

    let approval_hits = Arc::new(Mutex::new(0usize));
    let single_hits = Arc::new(Mutex::new(0usize));
    let batch_hits = Arc::new(Mutex::new(0usize));

    struct TestApproval(Arc<Mutex<usize>>);
    impl ApprovalCallback for TestApproval {
        fn approve<'a>(&'a self, _: &'a ApprovalRequest) -> ApprovalFuture<'a> {
            *self.0.lock().unwrap() += 1;
            Box::pin(async { Ok(ApprovalDecision::AllowOnce) })
        }
    }
    struct TestSingle(Arc<Mutex<usize>>);
    impl SingleAskCallback for TestSingle {
        fn ask_one<'a>(&'a self, question: &'a AskQuestion) -> SingleAskFuture<'a> {
            *self.0.lock().unwrap() += 1;
            let chosen = question
                .options
                .first()
                .map(|o| vec![o.id.clone()])
                .unwrap_or_default();
            Box::pin(async move {
                Ok(AskAnswer {
                    chosen_ids: chosen,
                    free_text: String::new(),
                    cancelled: false,
                })
            })
        }
    }
    struct TestBatch(Arc<Mutex<usize>>);
    impl AskUserCallback for TestBatch {
        fn ask<'a>(&'a self, questions: &'a [AskQuestion]) -> AskUserFuture<'a> {
            *self.0.lock().unwrap() += 1;
            let len = questions.len();
            Box::pin(async move {
                Ok((0..len)
                    .map(|_| AskAnswer {
                        chosen_ids: vec!["yes".into()],
                        free_text: String::new(),
                        cancelled: false,
                    })
                    .collect())
            })
        }
    }

    let project_mem = Arc::new(ProjectMemory::load_or_create(&paths, &cwd, 1_700_000_000).unwrap());
    let (obs_tx, mut obs_rx) = mpsc::channel(4);
    let distiller = Arc::new(Distiller::new(Arc::new(AcceptDistillClient)));

    let ask_policy = Arc::new(askuser::Policy::new(askuser::Mode::Ask));
    ask_policy.set_single_callback(Some(Arc::new(TestSingle(single_hits.clone()))));
    ask_policy.set_batch_callback(Some(Arc::new(TestBatch(batch_hits.clone()))));

    let server = http::MockHttp::start(vec![http::response("ok", "stop")]);
    let mut b = SessionBuilder::new(
        &paths,
        &cwd,
        http::deep(&server),
        Preference::Ask,
        "2026-12-17",
    )
    .unwrap();
    b.policy
        .set_approval_callback(Some(Arc::new(TestApproval(approval_hits.clone()))));
    b.ask_user = ask_policy.clone();
    b.memory.project = Some(project_mem.clone());
    b.memory.distiller = Some(distiller);
    b.memory.observe_results = Some(obs_tx);

    let initial = Session::new("model", "", "", false, false).unwrap();
    let rt = b
        .start(
            Storage::Create {
                store,
                session: initial,
            },
            &cancel,
        )
        .await
        .unwrap();
    assert!(rt.is_saving());
    assert!(rt.checkpoint().is_none());
    assert!(rt.memory_project().is_some());
    assert!(Arc::ptr_eq(rt.memory_project().unwrap(), &project_mem));
    assert_eq!(rt.policy().pref(), Preference::Ask);
    assert_eq!(rt.skills().len(), 0);

    // 1. Real memory_remember tool dispatch triggers TestApproval wired via SessionBuilder::policy.
    let ctx = ExecContext::new(rt.policy().clone());
    let mem_out = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "memory_remember",
            r#"{"name":"approved-rule","tagline":"verify callback","content":"Triggered via approval callback"}"#,
        )
        .await;
    assert!(mem_out.is_ok(), "memory_remember failed: {mem_out:?}");
    assert_eq!(*approval_hits.lock().unwrap(), 1);

    // 2. Real ask_user tool dispatch triggers TestBatch wired via SessionBuilder::ask_user.
    let ask_out = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "ask_user",
            r#"{"questions":[{"header":"Confirm","question":"Proceed?","options":[{"id":"yes","label":"Yes"},{"id":"no","label":"No"}]}]}"#,
        )
        .await;
    assert!(ask_out.is_ok(), "ask_user failed: {ask_out:?}");
    assert_eq!(*batch_hits.lock().unwrap(), 1);

    // 3. Clearing batch callback and dispatching propose triggers TestSingle wired via SessionBuilder::ask_user.
    ask_policy.set_batch_callback(None);
    rt.policy().set_workflow(Workflow::PlanAnalyze);
    let prop_out = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "propose",
            r#"{"problem":"cb check","steps":["one step"]}"#,
        )
        .await;
    assert!(prop_out.is_ok(), "propose failed: {prop_out:?}");
    assert_eq!(*single_hits.lock().unwrap(), 1);

    // 4. Real memory_observe tool dispatch delivers ObserveResult via b.memory.observe_results!
    let obs_out = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "memory_observe",
            r#"{"name":"prefer-tests","tagline":"always add tests","content":"Full details"}"#,
        )
        .await;
    assert!(obs_out.is_ok(), "memory_observe failed: {obs_out:?}");
    let observed = tokio::time::timeout(Duration::from_secs(3), obs_rx.recv())
        .await
        .expect("observe_results timed out")
        .expect("observe_results closed");
    assert_eq!(observed.name, "prefer-tests");
    assert_eq!(observed.outcome, ObserveOutcome::Saved);

    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn session_switch_error_recovery_and_active_guards() {
    use arbitrate_agent::hooks::{HookFuture, Observer, SessionEndEvent};
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_llm::{ChatRequest, Provider, ProviderFuture};
    use arbitrate_state::session::SessionError;
    use arbitrate_tools::cancel::CancelSignal;
    use tokio::sync::{Notify, mpsc, watch};

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_src, cancel) = CancelSource::new();

    struct EndCounter(Arc<Mutex<usize>>);
    impl Observer<SessionEndEvent> for EndCounter {
        fn observe<'a>(
            &'a self,
            _: &'a SessionEndEvent,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ()> {
            *self.0.lock().unwrap() += 1;
            Box::pin(async {})
        }
    }
    let end_count = Arc::new(Mutex::new(0usize));

    // 1. Parent metadata sync failure rollback + retry, persistent fork failure continuation,
    //    reset_for_new pre-switch cancel, and ledger.failed latching on all 4 ops + history_snapshot.
    let script = Script::new(vec![
        answer("t1"),
        answer("t2 after fork err"),
        answer("t3 after cancel"),
        answer("t4 commit fail"),
    ]);
    let mut cfg = script.config();
    cfg.model = "deepseek-v4.1-flash".into();
    cfg.hooks
        .register_session_end("cnt", Arc::new(EndCounter(end_count.clone())));
    let initial = Session::new("deepseek-v4.1-flash", "", "", false, false).unwrap();
    let parent_id = initial.id.clone();

    let mut rt = SessionBuilder::new(&paths, &cwd, cfg, Preference::Ask, "2026-12-17")
        .unwrap()
        .start(
            Storage::Create {
                store: store.clone(),
                session: initial,
            },
            &cancel,
        )
        .await
        .unwrap();
    run(&rt.agent, "turn 1").await;

    // 1a. Persistent fork_session failure (mismatched checkpoint) preserves parent lock & continues.
    let fork_err = rt
        .fork_session(|_| Some(make_checkpoint(paths.root(), &cwd, &parent_id, true, None)))
        .await
        .unwrap_err();
    assert!(fork_err.contains("does not match"));
    assert_eq!(rt.id, parent_id);
    assert!(matches!(
        store.open_for_resume(&parent_id),
        Err(SessionError::Locked { .. })
    ));
    run(&rt.agent, "turn 2 after failed fork").await;

    // 1b. reset_for_new cancelled before entry AND cancelled during reload_skills preserves session
    //     and lock, emits NO SessionEnd, and parent still accepts turns.
    let (pre_src, pre_cancel) = CancelSource::new();
    pre_src.cancel();
    assert!(
        rt.reset_for_new(&pre_cancel, None, None, |_| None)
            .await
            .is_err()
    );
    assert_eq!(rt.id, parent_id);
    assert_eq!(*end_count.lock().unwrap(), 0);

    let (mid_src, mid_cancel) = CancelSource::new();
    assert!(
        rt.reset_for_new(
            &mid_cancel,
            None,
            Some(Box::new(move || {
                mid_src.cancel();
                Ok(Arc::new(arbitrate_state::skill::SkillSet::new()))
            })),
            |_| None,
        )
        .await
        .is_err()
    );
    assert_eq!(rt.id, parent_id);
    assert_eq!(*end_count.lock().unwrap(), 0);
    assert!(matches!(
        store.open_for_resume(&parent_id),
        Err(SessionError::Locked { .. })
    ));
    run(&rt.agent, "turn 3 after cancelled reset").await;

    // 1c. Parent metadata sync failure rollback: change model, block parent jsonl -> first
    //     fork_session fails; second retry STILL fails (proving dirty metadata was rolled back,
    //     not silently dropped!); after unblocking, fork succeeds and parent header has new model!
    rt.agent.set_model("deepseek-v4.1-pro").unwrap();
    let jsonl_path = paths.sessions().join(format!("{parent_id}.jsonl"));
    let backup_path = jsonl_path.with_extension("jsonl.bak");
    std::fs::rename(&jsonl_path, &backup_path).unwrap();
    std::fs::create_dir_all(&jsonl_path).unwrap();
    std::fs::write(jsonl_path.join("block"), b"1").unwrap();

    assert!(rt.fork_session(|_| None).await.is_err());
    assert!(
        rt.fork_session(|_| None).await.is_err(),
        "retry must still fail because parent metadata rollback restored previous in-memory value"
    );
    assert_eq!(rt.id, parent_id);

    std::fs::remove_dir_all(&jsonl_path).unwrap();
    std::fs::rename(&backup_path, &jsonl_path).unwrap();

    let fork_ok = rt.fork_session(|_| None).await.unwrap();
    assert_eq!(fork_ok.parent_id, parent_id);
    assert_eq!(
        store.load(&parent_id).unwrap().session.model,
        "deepseek-v4.1-pro",
        "parent header must persist updated model after retry succeeds"
    );

    // 1d. Real commit failure latches ledger.failed == true and blocks all switch & prediction APIs.
    let child_id = fork_ok.active_id.clone();
    let child_jsonl = paths.sessions().join(format!("{child_id}.jsonl"));
    let child_bak = child_jsonl.with_extension("jsonl.bak");
    std::fs::rename(&child_jsonl, &child_bak).unwrap();
    std::fs::create_dir_all(&child_jsonl).unwrap();
    std::fs::write(child_jsonl.join("block"), b"1").unwrap();

    // Run a turn that fails during Ledger::commit -> latches failed.
    let _ = run(&rt.agent, "turn 4 triggers commit failure").await;
    assert!(rt.history_snapshot().unwrap().is_none());
    assert!(rt.compact_session(&cancel, |_| None).await.is_err());
    assert!(rt.fork_session(|_| None).await.is_err());
    assert!(
        rt.reset_for_new(&cancel, None, None, |_| None)
            .await
            .is_err()
    );
    let dummy_tok = arbitrate_agent::session::PredictionToken {
        session_id: rt.id.clone(),
        turn_version: rt.turn_version(),
    };
    assert!(
        rt.record_prediction(&dummy_tok, "pred", &cancel)
            .await
            .is_err()
    );

    std::fs::remove_dir_all(&child_jsonl).unwrap();
    std::fs::rename(&child_bak, &child_jsonl).unwrap();
    // Even after the path is restored, a header update cannot commit a failed turn.
    assert!(rt.goal_handle().set(&rt.id, "unsafe".into()).await.is_err());
    assert_eq!(rt.goal(), "");
    let shutdown_warnings = rt.shutdown().await;
    assert!(
        shutdown_warnings
            .iter()
            .any(|w| w.contains("session commit failed")),
        "expected session commit failed warning on shutdown, got {shutdown_warnings:?}"
    );

    // 2. Active-stream guards: while an Agent prompt is in flight, compact_session, fork_session,
    //    reset_for_new, and record_prediction ALL reject with "agent: prompt in progress".
    struct BlockingProvider {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl Provider for BlockingProvider {
        fn name(&self) -> &str {
            "blocking"
        }
        fn chat_stream<'a>(
            &'a self,
            _: &'a ChatRequest,
            _: watch::Receiver<bool>,
        ) -> ProviderFuture<'a> {
            let entered = self.entered.clone();
            let release = self.release.clone();
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    entered.notify_one();
                    release.notified().await;
                    let _ = tx
                        .send(arbitrate_llm::Event::TextDelta("done".into()))
                        .await;
                    let _ = tx.send(done("stop")).await;
                });
                Ok(rx)
            })
        }
    }

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let provider = Arc::new(BlockingProvider {
        entered: entered.clone(),
        release: release.clone(),
    });
    let mut active_cfg = AgentConfig::new(Lane::Provider(provider), "model");
    active_cfg.retry_backoff = Duration::ZERO;
    let mut active_rt =
        SessionBuilder::new(&paths, &cwd, active_cfg, Preference::Ask, "2026-12-17")
            .unwrap()
            .start(Storage::Memory(None), &cancel)
            .await
            .unwrap();

    let mut rx = active_rt.agent.prompt("in flight", cancel.clone()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .expect("provider entered");

    assert!(active_rt.agent.is_active());
    let active_tok = arbitrate_agent::session::PredictionToken {
        session_id: active_rt.id.clone(),
        turn_version: active_rt.turn_version(),
    };
    assert!(
        active_rt
            .compact_session(&cancel, |_| None)
            .await
            .unwrap_err()
            .contains("in progress")
    );
    assert!(
        active_rt
            .fork_session(|_| None)
            .await
            .unwrap_err()
            .contains("in progress")
    );
    assert!(
        active_rt
            .reset_for_new(&cancel, None, None, |_| None)
            .await
            .unwrap_err()
            .contains("in progress")
    );
    assert!(
        active_rt
            .record_prediction(&active_tok, "pred", &cancel)
            .await
            .unwrap_err()
            .contains("in progress")
    );

    release.notify_one();
    while rx.recv().await.is_some() {}
    assert!(!active_rt.agent.is_active());
    assert!(active_rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn worktree_tools_can_be_selected_in_a_non_git_project_without_saving() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let (_, cancel) = CancelSource::new();
    let mut builder = SessionBuilder::new(
        &paths,
        &dir.0,
        Script::new(vec![]).config(),
        Preference::Deny,
        "date",
    )
    .unwrap();
    builder.options.whitelist = "enter_worktree,exit_worktree";
    let runtime = builder.start(Storage::Memory(None), &cancel).await.unwrap();
    assert_eq!(
        runtime.tools.registry().names(),
        ["enter_worktree", "exit_worktree"]
    );
    assert!(runtime.shutdown().await.is_empty());
    assert!(!paths.root().exists());
}

#[tokio::test]
async fn worktree_manager_and_schemas_survive_session_switches_and_repo_types() {
    let dir = Dir::new();
    let git_dir = dir.0.join("git-project");
    let non_git_dir = dir.0.join("plain-project");
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::create_dir_all(&non_git_dir).unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["commit", "--allow-empty", "-m", "initial"],
    ] {
        let out = std::process::Command::new("git")
            .current_dir(&git_dir)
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
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    let home = dir.0.join("home");
    let (_, cancel) = CancelSource::new();
    let start_schemas = |project: &std::path::Path, date: &'static str, disk: bool| {
        let paths = Paths::from_root(home.clone());
        let project = project.to_path_buf();
        let cancel = cancel.clone();
        async move {
            let mut builder = SessionBuilder::new(
                &paths,
                &project,
                Script::new(vec![]).config(),
                Preference::Deny,
                date,
            )
            .unwrap();
            builder.options.whitelist = "enter_worktree,exit_worktree";
            let storage = if disk {
                let store = arbitrate_state::session::Store::at(paths.sessions()).unwrap();
                let session =
                    arbitrate_state::session::Session::new("model", "", "", false, false).unwrap();
                Storage::Create { store, session }
            } else {
                Storage::Memory(None)
            };
            let rt = builder.start(storage, &cancel).await.unwrap();
            let schemas: Vec<(String, String, String)> = rt
                .tools
                .registry()
                .wire()
                .iter()
                .map(|s| {
                    (
                        s.name.clone(),
                        s.description.clone(),
                        serde_json::to_string(&s.schema).unwrap(),
                    )
                })
                .collect();
            (rt, schemas)
        }
    };

    let (mut rt_git, git_schemas) = start_schemas(&git_dir, "2026-01-01", true).await;
    let (rt_plain, plain_schemas) = start_schemas(&non_git_dir, "2027-06-06", false).await;
    assert_eq!(git_schemas, plain_schemas);
    assert!(rt_plain.shutdown().await.is_empty());

    let mgr = rt_git.worktrees.clone().expect("worktree manager wired");
    let wt = mgr.create("", "", &cancel).await.unwrap();
    assert_eq!(mgr.list().len(), 1);

    let forked = rt_git.fork_session(|_| None).await.unwrap();
    assert_ne!(forked.active_id, forked.parent_id);
    assert_eq!(rt_git.worktrees.as_ref().unwrap().list().len(), 1);

    rt_git
        .reset_for_new(&cancel, None, None, |_| None)
        .await
        .unwrap();
    assert_eq!(rt_git.worktrees.as_ref().unwrap().list().len(), 1);

    assert!(mgr.cleanup(&wt.path, "keep", &cancel).await.is_ok());
    assert!(rt_git.shutdown().await.is_empty());
}

#[tokio::test]
async fn session_switches_reload_skills_preserve_agent_schema_wait_tasks_and_drop_tools() {
    use arbitrate_agent::hooks::{HookFuture, Observer, StopEvent};
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_core::types::Usage;
    use arbitrate_state::skill as state_skill;
    use arbitrate_state::subagents::ListFilter;
    use arbitrate_tools::cancel::{CancelSignal, ExecContext};
    use tokio::sync::{Notify, mpsc};

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_src, cancel) = CancelSource::new();

    let skill_one = cwd.join(".arbitrate").join("skills").join("skill-one");
    std::fs::create_dir_all(&skill_one).unwrap();
    std::fs::write(
        skill_one.join("SKILL.md"),
        "---\nname: skill-one\ndescription: initial skill\n---\nBody one\n",
    )
    .unwrap();
    let (loaded_skills, _) = state_skill::load(&state_skill::LoadOptions {
        project_dir: Some(cwd.clone()),
        user_skills_dir: Some(paths.user_skills()),
    });

    struct GateStopHook {
        gate_next: Mutex<bool>,
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl Observer<StopEvent> for GateStopHook {
        fn observe<'a>(
            &'a self,
            _: &'a StopEvent,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ()> {
            let gated = std::mem::replace(&mut *self.gate_next.lock().unwrap(), false);
            let entered = self.entered.clone();
            let release = self.release.clone();
            Box::pin(async move {
                if gated {
                    entered.notify_one();
                    release.notified().await;
                }
            })
        }
    }

    struct GateProvider {
        requests: Mutex<Vec<arbitrate_llm::ChatRequest>>,
    }
    impl arbitrate_llm::Provider for GateProvider {
        fn name(&self) -> &str {
            "gate"
        }
        fn chat_stream<'a>(
            &'a self,
            r: &'a arbitrate_llm::ChatRequest,
            _: tokio::sync::watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            self.requests.lock().unwrap().push(r.clone());
            let is_summary = r
                .messages
                .iter()
                .any(|m| m.content.contains("Summarise the conversation"));
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    let text = if is_summary {
                        "compact summary"
                    } else {
                        "child ok"
                    };
                    for ev in answer(text) {
                        let _ = tx.send(ev).await;
                    }
                });
                Ok(rx)
            })
        }
    }

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let stop_gate = Arc::new(GateStopHook {
        gate_next: Mutex::new(false),
        entered: entered.clone(),
        release: release.clone(),
    });
    let provider = Arc::new(GateProvider {
        requests: Mutex::new(Vec::new()),
    });
    let mut cfg = AgentConfig::new(Lane::Provider(provider.clone()), "model");
    cfg.retry_backoff = Duration::ZERO;
    cfg.hooks.register_stop("gate-stop", stop_gate.clone());

    let mut b = SessionBuilder::new(&paths, &cwd, cfg, Preference::Yolo, "date").unwrap();
    b.skills = Arc::new(loaded_skills);
    let initial = Session::new("model", "", "", false, false).unwrap();
    let mut rt = b
        .start(
            Storage::Create {
                store,
                session: initial,
            },
            &cancel,
        )
        .await
        .unwrap();

    let weak_tools = Arc::downgrade(&rt.tools);
    let agent_schema_bytes = |tools: &arbitrate_tools::tools::SessionTools| {
        let spec = tools
            .registry()
            .wire()
            .iter()
            .find(|s| s.name == "agent")
            .unwrap();
        serde_json::to_vec(spec).unwrap()
    };
    let initial_schema = agent_schema_bytes(&rt.tools);

    run(&rt.agent, "parent turn").await;

    // 1. fork_session updates parent_sid seen by new children and keeps agent schema identical.
    let fork = rt.fork_session(|_| None).await.unwrap();
    assert_eq!(agent_schema_bytes(&rt.tools), initial_schema);
    let ctx = ExecContext::new(rt.policy().clone());
    let r_fork = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"after-fork","prompt":"run"}"#,
        )
        .await
        .unwrap();
    assert!(
        r_fork.starts_with("[agent: completed] child ok"),
        "{r_fork}"
    );

    // 2. compact_session updates parent_sid seen by new children and keeps agent schema identical.
    let compact = rt.compact_session(&cancel, |_| None).await.unwrap();
    assert_ne!(compact.active_id, fork.active_id);
    assert_eq!(agent_schema_bytes(&rt.tools), initial_schema);
    let r_compact = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"after-compact","prompt":"run"}"#,
        )
        .await
        .unwrap();
    assert!(
        r_compact.starts_with("[agent: completed] child ok"),
        "{r_compact}"
    );

    // 3. reset_for_new hot-reloads skills_slot, waits for managed tasks before tracker.reset(),
    //    updates parent_sid, and keeps agent schema_json() byte-identical.
    let skill_two = cwd.join(".arbitrate").join("skills").join("skill-two");
    std::fs::create_dir_all(&skill_two).unwrap();
    std::fs::write(
        skill_two.join("SKILL.md"),
        "---\nname: skill-two\ndescription: hot skill for child\n---\nBody two\n",
    )
    .unwrap();

    *stop_gate.gate_next.lock().unwrap() = true;
    let waiter = tokio::spawn({
        let tools = rt.tools.clone();
        let ctx = ctx.clone();
        async move {
            tools
                .registry()
                .dispatch(
                    &ctx,
                    "agent",
                    r#"{"description":"in-flight","prompt":"wait"}"#,
                )
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());

    let new_out = {
        let mut reset_fut = Box::pin(rt.reset_for_new(&cancel, None, None, |_| None));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut reset_fut)
                .await
                .is_err(),
            "reset_for_new must wait for in-flight managed tasks before resetting tracker"
        );
        release.notify_one();
        reset_fut.await.unwrap()
    };
    assert_eq!(rt.tracker.cumulative(), Usage::default());
    assert_eq!(rt.tracker.cumulative_cost(), 0.0);
    assert_eq!(agent_schema_bytes(&rt.tools), initial_schema);

    let r_reset = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"after-reset","prompt":"run"}"#,
        )
        .await
        .unwrap();
    assert!(
        r_reset.starts_with("[agent: completed] child ok"),
        "{r_reset}"
    );

    {
        let reqs = provider.requests.lock().unwrap();
        let last_child = reqs.last().unwrap();
        assert!(
            last_child.messages[0].content.contains("skill-two"),
            "child after reset must see hot-reloaded skills_slot: {}",
            last_child.messages[0].content
        );
    }

    let list = rt
        .subagents
        .as_ref()
        .unwrap()
        .list_project(ListFilter::default())
        .await
        .unwrap();
    let parent_for = |desc: &str| {
        list.subagents
            .iter()
            .find(|s| s.description == desc)
            .unwrap()
            .parent_sid
            .as_str()
    };
    assert_eq!(parent_for("after-fork"), fork.active_id);
    assert_eq!(parent_for("after-compact"), compact.active_id);
    assert_eq!(parent_for("after-reset"), new_out.active_id);

    // 4. After shutdown, Weak<SessionTools> strong count drops to 0.
    let warnings = rt.shutdown().await;
    assert!(
        warnings.iter().any(|w| w.contains("agent:")),
        "abandoned waiter report expected at shutdown: {warnings:?}"
    );
    assert_eq!(weak_tools.strong_count(), 0);
    assert!(weak_tools.upgrade().is_none());
}

#[tokio::test]
async fn on_subagent_diagnostic_fires_on_normal_and_dropped_waiter_without_duplicate_on_shutdown() {
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_tools::cancel::ExecContext;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::{Notify, mpsc};

    struct DiagProvider {
        step: AtomicUsize,
        paths: Paths,
        cwd: std::path::PathBuf,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        parent_id: Mutex<String>,
    }
    impl arbitrate_llm::Provider for DiagProvider {
        fn name(&self) -> &str {
            "diag"
        }
        fn chat_stream<'a>(
            &'a self,
            r: &'a arbitrate_llm::ChatRequest,
            _: tokio::sync::watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let sub_id = r.session_id.clone();
            let parent_id = self.parent_id.lock().unwrap().clone();
            let paths = Paths::from_root(self.paths.root());
            let cwd = self.cwd.clone();
            let entered = self.entered.clone();
            let release = self.release.clone();
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    if n == 0 {
                        let sub_dir = paths
                            .subagent_session_dir(&cwd, &parent_id, &sub_id)
                            .unwrap();
                        std::fs::create_dir_all(sub_dir.join("transcript.jsonl")).unwrap();
                        for ev in answer("normal diag") {
                            let _ = tx.send(ev).await;
                        }
                    } else {
                        let idx = paths.subagents_index(&cwd);
                        std::fs::rename(&idx, idx.with_extension("bak")).unwrap();
                        std::fs::create_dir(&idx).unwrap();
                        entered.notify_one();
                        release.notified().await;
                        for ev in answer("dropped waiter") {
                            let _ = tx.send(ev).await;
                        }
                    }
                });
                Ok(rx)
            })
        }
    }

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_src, cancel) = CancelSource::new();

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let provider = Arc::new(DiagProvider {
        step: AtomicUsize::new(0),
        paths: Paths::from_root(paths.root()),
        cwd: cwd.clone(),
        entered: entered.clone(),
        release: release.clone(),
        parent_id: Mutex::new(String::new()),
    });
    let mut cfg = AgentConfig::new(Lane::Provider(provider.clone()), "model");
    cfg.retry_backoff = Duration::ZERO;

    let diag_log = Arc::new(Mutex::new(Vec::new()));
    let sink = diag_log.clone();
    let mut b = SessionBuilder::new(&paths, &cwd, cfg, Preference::Deny, "date").unwrap();
    b.on_subagent_diagnostic = Some(Arc::new(move |msg| sink.lock().unwrap().push(msg)));

    let session = Session::new("model", "", "", false, false).unwrap();
    *provider.parent_id.lock().unwrap() = session.id.clone();
    let rt = b
        .start(Storage::Create { store, session }, &cancel)
        .await
        .unwrap();
    let ctx = ExecContext::new(rt.policy().clone());

    // 1. Normal completion triggers on_subagent_diagnostic once.
    let res1 = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"normal-diag","prompt":"fail transcript"}"#,
        )
        .await
        .unwrap();
    assert!(res1.starts_with("[agent: completed] normal diag"), "{res1}");
    assert_eq!(diag_log.lock().unwrap().len(), 1);
    assert!(diag_log.lock().unwrap()[0].contains("transcript:"));

    // 2. Dropped waiter triggers on_subagent_diagnostic upon child settlement, without duplicating on shutdown().
    let waiter = tokio::spawn({
        let tools = rt.tools.clone();
        let ctx = ctx.clone();
        async move {
            tools
                .registry()
                .dispatch(
                    &ctx,
                    "agent",
                    r#"{"description":"drop-diag","prompt":"fail terminal index"}"#,
                )
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    release.notify_one();
    rt.tools.wait_tasks_idle().await;

    {
        let logs = diag_log.lock().unwrap();
        assert_eq!(logs.len(), 2, "{logs:?}");
        assert!(logs[1].contains("terminal index:"), "{logs:?}");
    }

    let shutdown_warnings = rt.shutdown().await;
    assert_eq!(diag_log.lock().unwrap().len(), 2);
    assert!(
        !shutdown_warnings
            .iter()
            .any(|w| w.contains("transcript:") || w.contains("terminal index:")),
        "shutdown must not duplicate on_subagent_diagnostic warnings: {shutdown_warnings:?}"
    );
}

#[tokio::test]
async fn session_switches_wait_for_managed_tasks_before_handoff_and_session_end() {
    use arbitrate_agent::hooks::{HookFuture, Observer, SessionEndEvent, StopEvent};
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_core::types::Usage;
    use arbitrate_tools::cancel::{CancelSignal, ExecContext};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::{Notify, mpsc};

    struct GateStopHook {
        gate_next: Mutex<bool>,
        entered: Arc<Notify>,
        release: Arc<Notify>,
        child_finished: Arc<AtomicBool>,
    }
    impl Observer<StopEvent> for GateStopHook {
        fn observe<'a>(
            &'a self,
            _: &'a StopEvent,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ()> {
            let gated = std::mem::replace(&mut *self.gate_next.lock().unwrap(), false);
            let entered = self.entered.clone();
            let release = self.release.clone();
            let child_finished = self.child_finished.clone();
            Box::pin(async move {
                if gated {
                    entered.notify_one();
                    release.notified().await;
                    child_finished.store(true, Ordering::SeqCst);
                }
            })
        }
    }

    struct SimpleProvider;
    impl arbitrate_llm::Provider for SimpleProvider {
        fn name(&self) -> &str {
            "blocking-switch"
        }
        fn chat_stream<'a>(
            &'a self,
            r: &'a arbitrate_llm::ChatRequest,
            _: tokio::sync::watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            let is_summary = r
                .messages
                .iter()
                .any(|m| m.content.contains("Summarise the conversation"));
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    let text = if is_summary { "summary ok" } else { "done" };
                    for ev in answer(text) {
                        let _ = tx.send(ev).await;
                    }
                });
                Ok(rx)
            })
        }
    }

    struct RecordSessionEnd {
        fired: Arc<AtomicBool>,
        child_finished: Arc<AtomicBool>,
        saw_child_finished: Arc<AtomicBool>,
        usages: Arc<Mutex<Vec<Usage>>>,
    }
    impl Observer<SessionEndEvent> for RecordSessionEnd {
        fn observe<'a>(
            &'a self,
            ev: &'a SessionEndEvent,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ()> {
            let fired = self.fired.clone();
            let child_finished = self.child_finished.clone();
            let saw_child_finished = self.saw_child_finished.clone();
            let usages = self.usages.clone();
            let usage = ev.usage;
            Box::pin(async move {
                saw_child_finished.store(child_finished.load(Ordering::SeqCst), Ordering::SeqCst);
                fired.store(true, Ordering::SeqCst);
                usages.lock().unwrap().push(usage);
            })
        }
    }

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_src, cancel) = CancelSource::new();

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let child_finished = Arc::new(AtomicBool::new(false));
    let stop_gate = Arc::new(GateStopHook {
        gate_next: Mutex::new(false),
        entered: entered.clone(),
        release: release.clone(),
        child_finished: child_finished.clone(),
    });
    let provider = Arc::new(SimpleProvider);
    let session_end_fired = Arc::new(AtomicBool::new(false));
    let session_end_saw_child_finished = Arc::new(AtomicBool::new(false));
    let session_end_usages = Arc::new(Mutex::new(Vec::new()));

    let mut cfg = AgentConfig::new(Lane::Provider(provider), "model");
    cfg.retry_backoff = Duration::ZERO;
    cfg.hooks.register_stop("gate-stop", stop_gate.clone());
    cfg.hooks.register_session_end(
        "record-session-end",
        Arc::new(RecordSessionEnd {
            fired: session_end_fired.clone(),
            child_finished: child_finished.clone(),
            saw_child_finished: session_end_saw_child_finished.clone(),
            usages: session_end_usages.clone(),
        }),
    );

    let b = SessionBuilder::new(&paths, &cwd, cfg, Preference::Yolo, "date").unwrap();
    let initial = Session::new("model", "", "", false, false).unwrap();
    let mut rt = b
        .start(
            Storage::Create {
                store: store.clone(),
                session: initial,
            },
            &cancel,
        )
        .await
        .unwrap();

    run(&rt.agent, "seed turn").await;
    let ctx = ExecContext::new(rt.policy().clone());

    let spawn_abandoned_subagent = |tools: Arc<arbitrate_tools::tools::SessionTools>,
                                    ctx: ExecContext,
                                    stop_gate: Arc<GateStopHook>,
                                    entered: Arc<Notify>,
                                    child_finished: Arc<AtomicBool>,
                                    desc: &'static str| async move {
        child_finished.store(false, Ordering::SeqCst);
        *stop_gate.gate_next.lock().unwrap() = true;
        let waiter = tokio::spawn(async move {
            let args = format!(r#"{{"description":"{desc}","prompt":"hold"}}"#);
            tools.registry().dispatch(&ctx, "agent", &args).await
        });
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
    };

    // 1. fork_session must wait for an abandoned managed task before publishing child usage.
    let before_fork_tokens = rt.tracker.cumulative().total_tokens;
    spawn_abandoned_subagent(
        rt.tools.clone(),
        ctx.clone(),
        stop_gate.clone(),
        entered.clone(),
        child_finished.clone(),
        "fork-in-flight",
    )
    .await;
    let fork = {
        let saw_finished_in_cp = child_finished.clone();
        let mut fut = Box::pin(rt.fork_session(move |_| {
            assert!(
                saw_finished_in_cp.load(Ordering::SeqCst),
                "fork_session must wait for managed tasks before building child checkpoint"
            );
            None
        }));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut fut)
                .await
                .is_err(),
            "fork_session must wait for abandoned managed tasks before handoff"
        );
        release.notify_one();
        fut.await.unwrap()
    };
    let forked_disk = store.load(&fork.active_id).unwrap();
    assert!(
        forked_disk.session.usage.total_tokens > before_fork_tokens,
        "forked session should include settled abandoned subagent usage: before={before_fork_tokens}, after={}",
        forked_disk.session.usage.total_tokens
    );

    // 2. apply_compact_summary must wait for an abandoned managed task before publishing child usage.
    let token = rt.compact_token().unwrap();
    let before_compact_tokens = rt.tracker.cumulative().total_tokens;
    spawn_abandoned_subagent(
        rt.tools.clone(),
        ctx.clone(),
        stop_gate.clone(),
        entered.clone(),
        child_finished.clone(),
        "compact-in-flight",
    )
    .await;
    let compact = {
        let saw_finished_in_cp = child_finished.clone();
        let mut fut = Box::pin(rt.apply_compact_summary(
            &token,
            "manual summary".into(),
            Usage::default(),
            &cancel,
            move |_| {
                assert!(
                    saw_finished_in_cp.load(Ordering::SeqCst),
                    "apply_compact_summary must wait for managed tasks before building child checkpoint"
                );
                None
            },
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut fut)
                .await
                .is_err(),
            "apply_compact_summary must wait for abandoned managed tasks before handoff"
        );
        release.notify_one();
        fut.await.unwrap()
    };
    let compacted_disk = store.load(&compact.active_id).unwrap();
    assert!(
        compacted_disk.session.usage.total_tokens > before_compact_tokens,
        "compacted session should include settled abandoned subagent usage: before={before_compact_tokens}, after={}",
        compacted_disk.session.usage.total_tokens
    );

    // 3. reset_for_new must wait for an abandoned managed task BEFORE reload/checkpoint/create/SessionEnd,
    //    and cancelling while waiting must abort cleanly without creating a new session on disk.
    let before_cancel_reset_sessions = store.list().unwrap().0.len();
    spawn_abandoned_subagent(
        rt.tools.clone(),
        ctx.clone(),
        stop_gate.clone(),
        entered.clone(),
        child_finished.clone(),
        "reset-cancel-in-flight",
    )
    .await;
    {
        let (reset_cancel_src, reset_cancel) = CancelSource::new();
        let mut fut = Box::pin(rt.reset_for_new(&reset_cancel, None, None, |_| {
            panic!("make_checkpoint must not run when reset_for_new is cancelled during wait");
        }));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut fut)
                .await
                .is_err(),
            "reset_for_new must wait for abandoned managed tasks before cancelling"
        );
        reset_cancel_src.cancel();
        release.notify_one();
        let err = fut.await.unwrap_err();
        assert_eq!(err, "new session cancelled");
    }
    assert!(!session_end_fired.load(Ordering::SeqCst));
    assert_eq!(
        store.list().unwrap().0.len(),
        before_cancel_reset_sessions,
        "cancelled reset_for_new must not leave an orphaned session file on disk"
    );

    let before_reset_tokens = rt.tracker.cumulative().total_tokens;
    spawn_abandoned_subagent(
        rt.tools.clone(),
        ctx.clone(),
        stop_gate.clone(),
        entered.clone(),
        child_finished.clone(),
        "reset-in-flight",
    )
    .await;
    {
        let saw_finished_in_cp = child_finished.clone();
        let mut fut = Box::pin(rt.reset_for_new(&cancel, None, None, move |_| {
            assert!(
                saw_finished_in_cp.load(Ordering::SeqCst),
                "reset_for_new must wait for managed tasks before building new checkpoint"
            );
            None
        }));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut fut)
                .await
                .is_err(),
            "reset_for_new must wait for abandoned managed tasks before SessionEnd"
        );
        assert!(
            !session_end_fired.load(Ordering::SeqCst),
            "SessionEnd hook must not fire before managed tasks settle"
        );
        release.notify_one();
        let _ = fut.await.unwrap();
    }
    assert!(session_end_fired.load(Ordering::SeqCst));
    assert!(
        session_end_saw_child_finished.load(Ordering::SeqCst),
        "SessionEnd hook must observe managed tasks already settled"
    );
    let recorded_usage = session_end_usages.lock().unwrap()[0];
    assert!(
        recorded_usage.total_tokens > before_reset_tokens,
        "SessionEnd event must observe settled abandoned subagent usage: before={before_reset_tokens}, recorded={}",
        recorded_usage.total_tokens
    );

    let _ = rt.shutdown().await;
}

#[tokio::test]
async fn shutdown_drains_background_subagents_before_tools_and_lock_release() {
    use arbitrate_agent::hooks::{HookFuture, Observer, SessionEndEvent};
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_state::{
        session::SessionLockProbe,
        subagents::{ListFilter, Status, SubagentStore},
    };
    use arbitrate_tools::cancel::{CancelSignal, ExecContext};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::{Notify, mpsc, watch};

    struct BgShutdownProvider {
        entered: Arc<Notify>,
        saw_cancel: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl arbitrate_llm::Provider for BgShutdownProvider {
        fn name(&self) -> &str {
            "bg-shutdown"
        }
        fn chat_stream<'a>(
            &'a self,
            _: &'a arbitrate_llm::ChatRequest,
            mut cancel: watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            let entered = self.entered.clone();
            let saw_cancel = self.saw_cancel.clone();
            let release = self.release.clone();
            Box::pin(async move {
                let (_tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    entered.notify_one();
                    while !*cancel.borrow() {
                        if cancel.changed().await.is_err() {
                            break;
                        }
                    }
                    saw_cancel.notify_one();
                    release.notified().await;
                    drop(_tx);
                });
                Ok(rx)
            })
        }
    }

    struct VerifySubagentSettledOnSessionEnd {
        sub_store: SubagentStore,
        parent_id: String,
        verified: Arc<AtomicBool>,
    }
    impl Observer<SessionEndEvent> for VerifySubagentSettledOnSessionEnd {
        fn observe<'a>(
            &'a self,
            _: &'a SessionEndEvent,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ()> {
            let list = self
                .sub_store
                .list_project(&ListFilter {
                    parent_sid: Some(self.parent_id.clone()),
                    status: None,
                })
                .unwrap();
            assert_eq!(list.subagents.len(), 1);
            assert_eq!(list.subagents[0].status, Status::Failed);
            assert_eq!(list.subagents[0].reason.as_deref(), Some("canceled"));
            self.verified.store(true, Ordering::SeqCst);
            Box::pin(async {})
        }
    }

    // 1. Shutdown drains background child BEFORE tools.shutdown(), SessionEnd, and lock release.
    {
        let dir = Dir::new();
        let cwd = canonical_project_root(&dir.0).unwrap();
        let paths = Paths::from_root(cwd.join("home"));
        let store = Store::at(paths.sessions()).unwrap();
        let sub_store = SubagentStore::new(&paths, &cwd);
        let initial = Session::new("model", "", "", false, false).unwrap();
        let parent_id = initial.id.clone();

        let entered = Arc::new(Notify::new());
        let saw_cancel = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let verified_end = Arc::new(AtomicBool::new(false));

        let mut cfg = AgentConfig::new(
            Lane::Provider(Arc::new(BgShutdownProvider {
                entered: entered.clone(),
                saw_cancel: saw_cancel.clone(),
                release: release.clone(),
            })),
            "model",
        );
        cfg.retry_backoff = Duration::ZERO;
        cfg.hooks.register_session_end(
            "verify-bg-settled",
            Arc::new(VerifySubagentSettledOnSessionEnd {
                sub_store,
                parent_id: parent_id.clone(),
                verified: verified_end.clone(),
            }),
        );

        let rt = SessionBuilder::new(&paths, &cwd, cfg, Preference::Yolo, "date")
            .unwrap()
            .start(
                Storage::Create {
                    store: store.clone(),
                    session: initial,
                },
                &CancelSource::new().1,
            )
            .await
            .unwrap();
        let ctx = ExecContext::new(rt.policy().clone());

        #[cfg(unix)]
        {
            let bg_cmd = rt
                .tools
                .registry()
                .dispatch(
                    &ctx,
                    "bash",
                    r#"{"command":"printf READY; exec /bin/sleep 30","run_in_background":true}"#,
                )
                .await
                .unwrap();
            assert!(bg_cmd.contains("bg-1"), "{bg_cmd}");
        }

        let tools_handle = rt.tools.clone();
        let spawned = rt
            .tools
            .registry()
            .dispatch(
                &ctx,
                "agent",
                r#"{"description":"bg-drain","prompt":"wait","run_in_background":true}"#,
            )
            .await
            .unwrap();
        assert!(spawned.starts_with("[agent: background started sub-sid="));
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();

        let mut shut_task = tokio::spawn(async move { rt.shutdown().await });
        tokio::time::timeout(Duration::from_secs(5), saw_cancel.notified())
            .await
            .unwrap();

        // While background subagent is still draining:
        // - D08 session lock is STILL Alive;
        // - SessionTools (e.g. bg-1) has NOT been shut down yet;
        // - SessionEnd has NOT fired yet.
        assert!(matches!(
            store.probe_session_lock(&parent_id),
            SessionLockProbe::Alive
        ));
        assert!(!verified_end.load(Ordering::SeqCst));
        #[cfg(unix)]
        {
            let poll = tools_handle
                .registry()
                .dispatch(&ctx, "monitor", r#"{"job":"bg-1"}"#)
                .await
                .unwrap();
            assert!(
                poll.contains("running"),
                "tools must not shut down before subagents: {poll}"
            );
        }

        release.notify_one();
        let warnings = tokio::time::timeout(Duration::from_secs(5), &mut shut_task)
            .await
            .unwrap()
            .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(verified_end.load(Ordering::SeqCst));
        assert!(matches!(
            store.probe_session_lock(&parent_id),
            SessionLockProbe::Inactive
        ));
        #[cfg(unix)]
        {
            let poll_after = tools_handle
                .registry()
                .dispatch(&ctx, "monitor", r#"{"job":"bg-1"}"#)
                .await
                .unwrap();
            assert!(!poll_after.contains("running"), "{poll_after}");
        }
    }

    // 2. Teardown diagnostic during shutdown() is delivered once via on_subagent_diagnostic
    //    without duplicating into shutdown() return warnings.
    {
        let dir = Dir::new();
        let cwd = canonical_project_root(&dir.0).unwrap();
        let paths = Paths::from_root(cwd.join("home"));
        let store = Store::at(paths.sessions()).unwrap();
        let initial = Session::new("model", "", "", false, false).unwrap();

        let entered = Arc::new(Notify::new());
        let saw_cancel = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let mut cfg = AgentConfig::new(
            Lane::Provider(Arc::new(BgShutdownProvider {
                entered: entered.clone(),
                saw_cancel: saw_cancel.clone(),
                release: release.clone(),
            })),
            "model",
        );
        cfg.retry_backoff = Duration::ZERO;

        let diags = Arc::new(Mutex::new(Vec::new()));
        let diags_sink = diags.clone();
        let mut b = SessionBuilder::new(&paths, &cwd, cfg, Preference::Deny, "date").unwrap();
        b.on_subagent_diagnostic = Some(Arc::new(move |m| diags_sink.lock().unwrap().push(m)));
        let rt = b
            .start(
                Storage::Create {
                    store,
                    session: initial,
                },
                &CancelSource::new().1,
            )
            .await
            .unwrap();
        let ctx = ExecContext::new(rt.policy().clone());
        let spawned = rt
            .tools
            .registry()
            .dispatch(
                &ctx,
                "agent",
                r#"{"description":"bg-diag","prompt":"wait","run_in_background":true}"#,
            )
            .await
            .unwrap();
        assert!(spawned.starts_with("[agent: background started sub-sid="));
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();

        let idx = paths.subagents_index(&cwd);
        std::fs::rename(&idx, idx.with_extension("bak")).unwrap();
        std::fs::create_dir(&idx).unwrap();

        let shut_task = tokio::spawn(async move { rt.shutdown().await });
        tokio::time::timeout(Duration::from_secs(5), saw_cancel.notified())
            .await
            .unwrap();
        release.notify_one();
        let warnings = shut_task.await.unwrap();
        let emitted = diags.lock().unwrap().clone();
        assert_eq!(emitted.len(), 1, "{emitted:?}");
        assert!(emitted[0].contains("terminal index:"), "{emitted:?}");
        assert!(
            !warnings.iter().any(|w| w.contains("terminal index:")),
            "shutdown must not duplicate diagnostics: {warnings:?}"
        );
    }
}

#[tokio::test]
async fn hook_order_bg_notifier_before_shell_runner_and_child_hook_isolation() {
    use arbitrate_agent::hooks::{HookFuture, ProcessCommand, ProcessExecutor, ProcessOutput};
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_state::{
        memory::{Entry, ProjectMemory},
        subagents::ListFilter,
    };
    use arbitrate_tools::{bgjob::CaptureStatus, cancel::CancelSignal};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;

    struct ToggleExec {
        runs: Mutex<Vec<String>>,
    }
    impl ProcessExecutor for ToggleExec {
        fn run<'a>(
            &'a self,
            request: ProcessCommand,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ProcessOutput> {
            let is_syntax = request.args.first().is_some_and(|a| a == "-n");
            if !is_syntax
                && let Some((_, sid)) = request.env.iter().find(|(k, _)| k == "SEEK_SESSION_ID")
            {
                self.runs.lock().unwrap().push(sid.clone());
            }
            Box::pin(async move {
                ProcessOutput {
                    status: CaptureStatus::Exited(0),
                    stdout: b"hook injected\n".to_vec(),
                    stderr: Vec::new(),
                    cleanup_error: None,
                }
            })
        }
    }

    struct HookProbeProvider {
        parent_requests: Mutex<Vec<arbitrate_llm::ChatRequest>>,
        child_requests: Mutex<Vec<arbitrate_llm::ChatRequest>>,
        bg_step: AtomicUsize,
    }
    impl arbitrate_llm::Provider for HookProbeProvider {
        fn name(&self) -> &str {
            "hook-probe"
        }
        fn chat_stream<'a>(
            &'a self,
            req: &'a arbitrate_llm::ChatRequest,
            _: tokio::sync::watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            let is_bg = req
                .messages
                .iter()
                .any(|m| m.role == "user" && m.content.starts_with("bg task"));
            let is_fg = req
                .messages
                .iter()
                .any(|m| m.role == "user" && m.content.starts_with("fg task"));
            if is_bg {
                self.child_requests.lock().unwrap().push(req.clone());
                self.bg_step.fetch_add(1, Ordering::SeqCst);
            } else if is_fg {
                self.child_requests.lock().unwrap().push(req.clone());
            } else {
                self.parent_requests.lock().unwrap().push(req.clone());
            }
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    let msg = if is_bg {
                        "bg secret result"
                    } else if is_fg {
                        "fg child done"
                    } else {
                        "parent ok"
                    };
                    for ev in answer(msg) {
                        let _ = tx.send(ev).await;
                    }
                });
                Ok(rx)
            })
        }
    }

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let user_hooks = paths.user_hooks_toml();
    std::fs::create_dir_all(user_hooks.parent().unwrap()).unwrap();
    std::fs::write(
        &user_hooks,
        "[[pre_prompt_inject]]\nname = 'shell-gate'\ncommand = 'echo gate'\n",
    )
    .unwrap();

    let project_mem = Arc::new(ProjectMemory::load_or_create(&paths, &cwd, 1_700_000_000).unwrap());
    project_mem
        .add(Entry::new("rule-a", "tagline", "body"), 1_700_000_000)
        .unwrap();

    let exec = Arc::new(ToggleExec {
        runs: Mutex::new(Vec::new()),
    });
    let provider = Arc::new(HookProbeProvider {
        parent_requests: Mutex::new(Vec::new()),
        child_requests: Mutex::new(Vec::new()),
        bg_step: AtomicUsize::new(0),
    });
    let mut cfg = AgentConfig::new(Lane::Provider(provider.clone()), "model");
    cfg.retry_backoff = Duration::ZERO;

    let (wake_tx, mut wake_rx) = mpsc::unbounded_channel();
    let mut b = SessionBuilder::new(&paths, &cwd, cfg, Preference::Deny, "date").unwrap();
    b.executor = exec.clone();
    b.memory.project = Some(project_mem);
    b.memory.clock = Arc::new(|| 1_700_000_000);
    b.on_subagent_wake = Some(Arc::new(move || {
        let _ = wake_tx.send(());
    }));

    let rt = b
        .start(
            Storage::Create {
                store,
                session: Session::new("model", "", "", false, false).unwrap(),
            },
            &CancelSource::new().1,
        )
        .await
        .unwrap();
    let manager = rt.subagents.as_ref().unwrap().clone();
    let ctx = arbitrate_tools::cancel::ExecContext::new(rt.policy().clone());

    // 1. Spawn bg task and wait for notice to enter pending queue.
    let bg = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"bg-hook","prompt":"bg task","run_in_background":true}"#,
        )
        .await
        .unwrap();
    assert!(bg.starts_with("[agent: background started sub-sid="));
    tokio::time::timeout(Duration::from_secs(5), async {
        while manager.pending_done_count() < 1 {
            wake_rx.recv().await.unwrap();
        }
    })
    .await
    .unwrap();

    // 2. Run a foreground child while parent has a pending bg notice:
    //    child must NOT absorb parent's notice, and must NOT duplicate MemoryHook or ShellRunner.
    let fg = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"fg-hook","prompt":"fg task"}"#,
        )
        .await
        .unwrap();
    assert!(fg.starts_with("[agent: completed] fg child done"), "{fg}");
    assert_eq!(manager.pending_done_count(), 1);

    let list = manager.list_project(ListFilter::default()).await.unwrap();
    let fg_sid = &list
        .subagents
        .iter()
        .find(|s| s.description == "fg-hook")
        .unwrap()
        .sub_sid;
    {
        let child_reqs = provider.child_requests.lock().unwrap();
        let fg_req = child_reqs.last().unwrap();
        assert!(
            fg_req.messages.iter().all(
                |m| !m.content.contains("bg secret result") && !m.content.contains("<context>")
            ),
            "child must not absorb parent pending notice: {:?}",
            fg_req.messages
        );
        let mem_msgs = fg_req
            .messages
            .iter()
            .filter(|m| m.content.contains("memory.index"))
            .count();
        assert_eq!(mem_msgs, 1, "child must not mount duplicate MemoryHook");
    }
    assert_eq!(
        exec.runs
            .lock()
            .unwrap()
            .iter()
            .filter(|id| *id == fg_sid)
            .count(),
        1,
        "child must not mount duplicate ShellRunner: {:?}",
        exec.runs.lock().unwrap()
    );

    // A registry supplied by a host may already contain a parent notifier,
    // under an arbitrary registration name. Its children must not inherit it.
    let mut reused = AgentConfig::new(Lane::Provider(provider.clone()), "model");
    reused.hooks.register_pre_prompt(
        "external-notifier",
        Arc::new(arbitrate_agent::subagent::Notifier::new(manager.clone())),
    );
    let mut second = SessionBuilder::new(&paths, &cwd, reused, Preference::Deny, "date").unwrap();
    second.executor = exec.clone();
    let other = second
        .start(
            Storage::Create {
                store: Store::at(paths.sessions()).unwrap(),
                session: Session::new("model", "", "", false, false).unwrap(),
            },
            &CancelSource::new().1,
        )
        .await
        .unwrap();
    let result = other
        .tools
        .registry()
        .dispatch(
            &arbitrate_tools::cancel::ExecContext::new(other.policy().clone()),
            "agent",
            r#"{"description":"external-hook","prompt":"fg task"}"#,
        )
        .await
        .unwrap();
    assert!(
        result.starts_with("[agent: completed] fg child done"),
        "{result}"
    );
    assert_eq!(
        manager.pending_done_count(),
        1,
        "inherited notifier stole the parent's notice"
    );
    assert!(other.shutdown().await.is_empty());

    // 3. Parent turn runs PrePrompt hooks in exact order:
    //    MemoryHook -> bgNotifier -> ShellRunner (pre_prompt_inject) -> user prompt.
    run(&rt.agent, "parent succeeds").await;
    assert_eq!(manager.pending_done_count(), 0);
    {
        let preqs = provider.parent_requests.lock().unwrap();
        assert_eq!(preqs.len(), 1);
        let msgs = &preqs[0].messages;
        let mem_idx = msgs
            .iter()
            .position(|m| m.content.contains("memory.index"))
            .expect("memory.index present");
        let bg_idx = msgs
            .iter()
            .position(|m| m.content.contains("bg secret result"))
            .expect("bg notice present");
        let shell_idx = msgs
            .iter()
            .position(|m| m.content.contains("hook injected"))
            .expect("shell pre_prompt_inject present");
        let user_idx = msgs
            .iter()
            .position(|m| m.content.starts_with("parent succeeds"))
            .expect("user message present");
        assert!(
            mem_idx < bg_idx && bg_idx < shell_idx && shell_idx < user_idx,
            "expected MemoryHook < bgNotifier < ShellRunner < user; got mem={mem_idx}, bg={bg_idx}, shell={shell_idx}, user={user_idx}: {msgs:?}"
        );
    }
    assert!(
        manager
            .list_project(ListFilter::default())
            .await
            .unwrap()
            .subagents
            .iter()
            .find(|s| s.description == "bg-hook")
            .unwrap()
            .notified
    );
    assert!(rt.shutdown().await.is_empty());
}

#[test]
fn cancel_after_new_header_publication_keeps_the_original_session() {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(cancel_after_new_header_publication());
}

async fn cancel_after_new_header_publication() {
    use arbitrate_core::paths::canonical_project_root;
    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (source, cancel) = CancelSource::new();
    let initial = Session::new("model", "", "", false, false).unwrap();
    let original = initial.id.clone();
    let mut rt = SessionBuilder::new(
        &paths,
        &cwd,
        Script::new(vec![]).config(),
        Preference::Deny,
        "date",
    )
    .unwrap()
    .start(
        Storage::Create {
            store: store.clone(),
            session: initial,
        },
        &cancel,
    )
    .await
    .unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let (release, blocked) = std::sync::mpsc::channel();
        let reset = rt.reset_for_new(&cancel, None, None, |id| {
            tokio::task::spawn_blocking(move || blocked.recv_timeout(Duration::from_secs(5)));
            tx.send(id.to_owned()).unwrap();
            None
        });
        tokio::pin!(reset);
        // Stop polling the switch while the blocking pool publishes the new header.
        let prepared = tokio::select! {
            biased;
            id = rx => id.unwrap(),
            result = &mut reset => panic!("unexpected early reset: {result:?}"),
        };
        release.send(()).unwrap();
        let path = store.dir().join(format!("{prepared}.jsonl"));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !path.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        source.cancel();
        assert_eq!(reset.await.unwrap_err(), "new session cancelled");
        assert!(!path.exists());
    }
    assert_eq!(rt.id, original);
    assert_eq!(rt.subagents.as_ref().unwrap().active_parent_id(), original);
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn reset_for_new_preserves_bg_on_cancel_and_drains_without_marking_notified_for_resume() {
    use arbitrate_agent::hooks::{HookFuture, Observer, SessionEndEvent};
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_state::subagents::{ListFilter, Status};
    use arbitrate_tools::cancel::{CancelSignal, ExecContext};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::{Notify, mpsc, watch};

    // During SessionEnd the old parent is still published, even after its children drain.
    struct HoldEnd(Notify, Notify);
    impl Observer<SessionEndEvent> for HoldEnd {
        fn observe<'a>(
            &'a self,
            _: &'a SessionEndEvent,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ()> {
            Box::pin(async move {
                self.0.notify_one();
                self.1.notified().await;
            })
        }
    }
    struct ResetBgProvider {
        step: AtomicUsize,
        bg2_entered: Arc<Notify>,
        bg2_release: Arc<Notify>,
        p2_requests: Mutex<Vec<arbitrate_llm::ChatRequest>>,
    }
    impl arbitrate_llm::Provider for ResetBgProvider {
        fn name(&self) -> &str {
            "reset-bg"
        }
        fn chat_stream<'a>(
            &'a self,
            req: &'a arbitrate_llm::ChatRequest,
            mut cancel: watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            if req
                .messages
                .iter()
                .any(|m| m.role == "user" && m.content.starts_with("p2 check"))
            {
                self.p2_requests.lock().unwrap().push(req.clone());
                return Box::pin(async move {
                    let (tx, rx) = mpsc::channel(4);
                    tokio::spawn(async move {
                        for ev in answer("p2 ok") {
                            let _ = tx.send(ev).await;
                        }
                    });
                    Ok(rx)
                });
            }
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let bg2_entered = self.bg2_entered.clone();
            let bg2_release = self.bg2_release.clone();
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    match n {
                        0 => {
                            for ev in answer("bg1 completed before clear") {
                                let _ = tx.send(ev).await;
                            }
                        }
                        1 => {
                            bg2_entered.notify_one();
                            tokio::select! {
                                _ = bg2_release.notified() => {
                                    for ev in answer("bg2 should not reach here on reset") {
                                        let _ = tx.send(ev).await;
                                    }
                                }
                                _ = async {
                                    while !*cancel.borrow() {
                                        if cancel.changed().await.is_err() {
                                            break;
                                        }
                                    }
                                } => {}
                            }
                        }
                        _ => {
                            for ev in answer("bg3 on new session") {
                                let _ = tx.send(ev).await;
                            }
                        }
                    }
                });
                Ok(rx)
            })
        }
    }

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_src, cancel) = CancelSource::new();

    let bg2_entered = Arc::new(Notify::new());
    let bg2_release = Arc::new(Notify::new());
    let provider = Arc::new(ResetBgProvider {
        step: AtomicUsize::new(0),
        bg2_entered: bg2_entered.clone(),
        bg2_release: bg2_release.clone(),
        p2_requests: Mutex::new(Vec::new()),
    });
    let mut cfg = AgentConfig::new(Lane::Provider(provider.clone()), "model");
    let hold = Arc::new(HoldEnd(Notify::new(), Notify::new()));
    cfg.hooks.register_session_end("hold-end", hold.clone());
    cfg.retry_backoff = Duration::ZERO;

    let (wake_tx, mut wake_rx) = mpsc::unbounded_channel();
    let mut b = SessionBuilder::new(&paths, &cwd, cfg, Preference::Deny, "date").unwrap();
    b.on_subagent_wake = Some(Arc::new(move || {
        let _ = wake_tx.send(());
    }));
    let initial = Session::new("model", "", "", false, false).unwrap();
    let p1_id = initial.id.clone();

    let mut rt = b
        .start(
            Storage::Create {
                store: store.clone(),
                session: initial,
            },
            &cancel,
        )
        .await
        .unwrap();
    let manager = rt.subagents.as_ref().unwrap().clone();
    let ctx = ExecContext::new(rt.policy().clone());

    // 1. bg1 finishes undelivered on P1; bg2 starts and blocks.
    rt.tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"bg1-undelivered","prompt":"work1","run_in_background":true}"#,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while manager.pending_done_count() < 1 {
            wake_rx.recv().await.unwrap();
        }
    })
    .await
    .unwrap();

    rt.tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"bg2-running","prompt":"work2","run_in_background":true}"#,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), bg2_entered.notified())
        .await
        .unwrap();

    // 2. Failing / cancelled reset_for_new leaves P1, bg2 (Active), and bg1 pending notice untouched.
    let err_cp = rt
        .reset_for_new(&cancel, None, None, |_| {
            Some(make_checkpoint(paths.root(), &cwd, &p1_id, false, None))
        })
        .await
        .unwrap_err();
    assert!(err_cp.contains("does not match"));
    let (mid_src, mid_sig) = CancelSource::new();
    let err_cancel = rt
        .reset_for_new(
            &mid_sig,
            None,
            Some(Box::new(move || {
                mid_src.cancel();
                Ok(Arc::new(arbitrate_state::skill::SkillSet::new()))
            })),
            |_| None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_cancel, "new session cancelled");
    assert_eq!(rt.id, p1_id);
    assert_eq!(manager.active_count(), 1);
    assert_eq!(manager.pending_done_count(), 1);

    // 3. Real reset_for_new drains & cancels bg2, clears in-memory pending WITHOUT writing Event::notified,
    //    and allows P2 to launch bg3 normally.
    let tools = rt.tools.clone();
    let new_out = {
        let reset = rt.reset_for_new(&cancel, None, None, |_| None);
        tokio::pin!(reset);
        tokio::select! {
            result = &mut reset => panic!("reset finished before SessionEnd: {result:?}"),
            () = hold.0.notified() => {}
        }
        let refused = tools.registry().dispatch(
            &ctx, "agent",
            r#"{"description":"between-parents","prompt":"must not run","run_in_background":true}"#,
        ).await.unwrap();
        hold.1.notify_one();
        assert!(
            refused.starts_with("[agent: failed reason=spawn_error]"),
            "{refused:?}"
        );
        reset.await.unwrap()
    };
    hold.1.notify_one(); // final shutdown
    assert_ne!(new_out.active_id, p1_id);
    assert_eq!(manager.active_count(), 0);
    assert_eq!(manager.pending_done_count(), 0);

    let list_after_reset = manager.list_project(ListFilter::default()).await.unwrap();
    let bg1_row = list_after_reset
        .subagents
        .iter()
        .find(|s| s.description == "bg1-undelivered")
        .unwrap();
    let bg2_row = list_after_reset
        .subagents
        .iter()
        .find(|s| s.description == "bg2-running")
        .unwrap();
    assert_eq!(bg1_row.status, Status::Completed);
    assert!(
        !bg1_row.notified,
        "reset must NOT mark old notices notified on disk"
    );
    assert_eq!(bg2_row.status, Status::Failed);
    assert_eq!(bg2_row.reason.as_deref(), Some("canceled"));
    assert!(!bg2_row.notified);

    rt.tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"bg3-new","prompt":"work3","run_in_background":true}"#,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while manager.pending_done_count() < 1 {
            wake_rx.recv().await.unwrap();
        }
    })
    .await
    .unwrap();
    run(&rt.agent, "p2 check").await;
    {
        let p2_reqs = provider.p2_requests.lock().unwrap();
        assert_eq!(p2_reqs.len(), 1);
        assert!(
            p2_reqs[0]
                .messages
                .iter()
                .any(|m| m.content.contains("bg3 on new session"))
        );
        assert!(
            p2_reqs[0]
                .messages
                .iter()
                .all(|m| !m.content.contains("bg1 completed before clear"))
        );
    }
    assert!(rt.shutdown().await.is_empty());

    // 4. Reopening old parent P1 recovers BOTH bg1 (resumed) and bg2 (failed canceled).
    let reopened = store.open_for_resume(&p1_id).unwrap().writer;
    let rt_p1 = SessionBuilder::new(
        &paths,
        &cwd,
        Script::new(vec![]).config(),
        Preference::Deny,
        "date",
    )
    .unwrap()
    .start(Storage::Save(reopened), &cancel)
    .await
    .unwrap();
    let p1_mgr = rt_p1.subagents.as_ref().unwrap();
    assert_eq!(p1_mgr.recover_notices().await.unwrap(), 2);
    let recovered = p1_mgr.pending_notices();
    assert_eq!(recovered.len(), 2);
    assert!(
        recovered
            .iter()
            .any(|n| n.sub_sid == bg1_row.sub_sid
                && n.summary.contains("bg1 completed before clear"))
    );
    assert!(
        recovered
            .iter()
            .any(|n| n.sub_sid == bg2_row.sub_sid && n.summary.contains("reason=canceled"))
    );
    assert!(rt_p1.shutdown().await.is_empty());
}

#[tokio::test]
async fn fork_and_compact_retain_parent_lock_while_bg_active_and_release_on_drain() {
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_core::types::Usage;
    use arbitrate_state::{
        session::SessionLockProbe,
        subagents::{ListFilter, Status},
    };
    use arbitrate_tools::cancel::ExecContext;
    use tokio::sync::{Notify, mpsc, watch};

    struct LockTestProvider {
        bg1_entered: Arc<Notify>,
        bg1_release: Arc<Notify>,
        bg2_entered: Arc<Notify>,
        bg2_release: Arc<Notify>,
    }
    impl arbitrate_llm::Provider for LockTestProvider {
        fn name(&self) -> &str {
            "lock-retain"
        }
        fn chat_stream<'a>(
            &'a self,
            req: &'a arbitrate_llm::ChatRequest,
            _: watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            let user = req
                .messages
                .iter()
                .find(|m| m.role == "user")
                .map(|m| m.content.as_str())
                .unwrap_or("")
                .to_owned();
            let bg1_entered = self.bg1_entered.clone();
            let bg1_release = self.bg1_release.clone();
            let bg2_entered = self.bg2_entered.clone();
            let bg2_release = self.bg2_release.clone();
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    let reply = if user.starts_with("bg1") {
                        bg1_entered.notify_one();
                        bg1_release.notified().await;
                        "bg1 done"
                    } else if user.starts_with("bg2") {
                        bg2_entered.notify_one();
                        bg2_release.notified().await;
                        "bg2 done"
                    } else {
                        "parent turn ok"
                    };
                    for ev in answer(reply) {
                        let _ = tx.send(ev).await;
                    }
                });
                Ok(rx)
            })
        }
    }

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(cwd.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_src, cancel) = CancelSource::new();

    let bg1_entered = Arc::new(Notify::new());
    let bg1_release = Arc::new(Notify::new());
    let bg2_entered = Arc::new(Notify::new());
    let bg2_release = Arc::new(Notify::new());
    let provider = Arc::new(LockTestProvider {
        bg1_entered: bg1_entered.clone(),
        bg1_release: bg1_release.clone(),
        bg2_entered: bg2_entered.clone(),
        bg2_release: bg2_release.clone(),
    });
    let mut cfg = AgentConfig::new(Lane::Provider(provider), "model");
    cfg.retry_backoff = Duration::ZERO;

    let (wake_tx, mut wake_rx) = mpsc::unbounded_channel();
    let mut b = SessionBuilder::new(&paths, &cwd, cfg, Preference::Deny, "date").unwrap();
    b.on_subagent_wake = Some(Arc::new(move || {
        let _ = wake_tx.send(());
    }));
    let initial = Session::new("model", "", "", false, false).unwrap();
    let p1 = initial.id.clone();

    let mut rt = b
        .start(
            Storage::Create {
                store: store.clone(),
                session: initial,
            },
            &cancel,
        )
        .await
        .unwrap();
    let manager = rt.subagents.as_ref().unwrap().clone();
    let ctx = ExecContext::new(rt.policy().clone());

    run(&rt.agent, "seed").await;
    let (ledger_usage, ledger_cost) = rt.tracker.cumulative_with_cost();
    let p1_disk = store.load(&p1).unwrap().session;
    assert_eq!(p1_disk.usage, ledger_usage);
    assert!((p1_disk.cumulative_cost_usd - ledger_cost).abs() < 1e-12);

    // 1. /branch while bg1 is active on P1 retains P1's D08 lock until bg1 drains.
    rt.tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"bg1-on-p1","prompt":"bg1","run_in_background":true}"#,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), bg1_entered.notified())
        .await
        .unwrap();

    let fork = rt.fork_session(|_| None).await.unwrap();
    let p2 = fork.active_id.clone();
    assert_eq!(fork.parent_id, p1);
    assert!(matches!(
        store.probe_session_lock(&p1),
        SessionLockProbe::Alive
    ));
    assert!(matches!(
        store.probe_session_lock(&p2),
        SessionLockProbe::Alive
    ));

    // Spawn bg2 on P2 while bg1 on P1 is still active.
    rt.tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"bg2-on-p2","prompt":"bg2","run_in_background":true}"#,
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), bg2_entered.notified())
        .await
        .unwrap();

    // Release bg1 only -> P1 lock releases once bg1 finishes terminal write, even while bg2 is active!
    bg1_release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        while manager.pending_done_count() < 1 {
            wake_rx.recv().await.unwrap();
        }
        loop {
            if matches!(store.probe_session_lock(&p1), SessionLockProbe::Inactive) {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(manager.active_count(), 1);
    assert!(
        manager
            .pending_notices()
            .iter()
            .any(|n| n.description == "bg1-on-p1" && n.status == "completed")
    );

    // 2. /compact while bg2 is active on P2 retains P2's lock until bg2 finishes, and preserves generation.
    let token = rt.compact_token().unwrap();
    let compact = rt
        .apply_compact_summary(
            &token,
            "compacted".into(),
            Usage::default(),
            &cancel,
            |_| None,
        )
        .await
        .unwrap();
    let p3 = compact.active_id.clone();
    assert_eq!(compact.snapshot_id.as_deref(), Some(p2.as_str()));
    assert!(matches!(
        store.probe_session_lock(&p2),
        SessionLockProbe::Alive
    ));

    bg2_release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        while manager.pending_done_count() < 2 {
            wake_rx.recv().await.unwrap();
        }
        loop {
            if matches!(store.probe_session_lock(&p2), SessionLockProbe::Inactive) {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let list = manager.list_project(ListFilter::default()).await.unwrap();
    assert_eq!(list.subagents.len(), 2);
    assert!(list.subagents.iter().all(|s| s.status == Status::Completed));
    assert_eq!(manager.pending_done_count(), 2);

    // 3. /branch and /compact with NO active bg on P3 release old parent lock immediately.
    let fork_clean = rt.fork_session(|_| None).await.unwrap();
    assert!(matches!(
        store.probe_session_lock(&p3),
        SessionLockProbe::Inactive
    ));
    let p4 = fork_clean.active_id;
    let tok4 = rt.compact_token().unwrap();
    let _compact_clean = rt
        .apply_compact_summary(&tok4, "clean".into(), Usage::default(), &cancel, |_| None)
        .await
        .unwrap();
    assert!(matches!(
        store.probe_session_lock(&p4),
        SessionLockProbe::Inactive
    ));

    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn goal_switch_and_write_failure() {
    for saving in [true, false] {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let mut session = Session::new("model", "", "", false, false).unwrap();
        session.goal = "from history".to_owned();
        let storage = if saving {
            Storage::Create {
                store: Store::at(paths.sessions()).unwrap(),
                session,
            }
        } else {
            Storage::Memory(Some(session))
        };
        let (_source, cancel) = CancelSource::new();
        let mut runtime = SessionBuilder::new(
            &paths,
            &dir.0,
            Script::new(vec![]).config(),
            Preference::Ask,
            "date",
        )
        .unwrap()
        .start(storage, &cancel)
        .await
        .unwrap();
        let handle = runtime.goal_handle();
        assert_eq!(runtime.goal(), "from history");
        assert!(handle.set("wrong-session", "stale".into()).await.is_err());
        handle.set(&runtime.id, "keep me".into()).await.unwrap();
        assert_eq!(runtime.goal(), "keep me");
        let id = runtime.id.clone();
        if saving {
            // Fail atomic publication without opening another writer for the session.
            let path = paths.sessions().join(format!("{id}.jsonl"));
            let backup = path.with_extension("backup");
            std::fs::rename(&path, &backup).unwrap();
            std::fs::create_dir(&path).unwrap();
            assert!(handle.set(&id, String::new()).await.is_err());
            assert_eq!(runtime.goal(), "keep me");
            std::fs::remove_dir(&path).unwrap();
            std::fs::rename(&backup, &path).unwrap();
            assert!(
                runtime
                    .reset_for_new(&cancel, None, None, |_| {
                        _source.cancel();
                        None
                    })
                    .await
                    .is_err()
            );
            assert_eq!(runtime.goal(), "keep me");
        }
        let (_next, cancel) = CancelSource::new();
        runtime
            .reset_for_new(&cancel, None, None, |_| None)
            .await
            .unwrap();
        assert_eq!(runtime.goal(), "");
        if saving {
            assert!(handle.set(&id, String::new()).await.is_err());
            assert_eq!(
                Store::at(paths.sessions())
                    .unwrap()
                    .load(&id)
                    .unwrap()
                    .session
                    .goal,
                "keep me"
            );
        } else {
            assert!(!paths.sessions().exists());
        }
        runtime.shutdown().await;
    }
}
