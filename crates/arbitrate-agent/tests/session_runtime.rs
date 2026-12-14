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
