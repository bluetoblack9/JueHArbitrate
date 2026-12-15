//! End-to-end M2 acceptance across state, agent, tools, and the product CLI.
mod support;
use arbitrate_state::session::{Session, Store};
use serde_json::Value;
use std::{
    fs,
    process::{Command, Output},
};
use support::{
    TempRoot,
    mock_http::{MockHttp, Reply},
};

fn invoke(root: &TempRoot, server: &MockHttp, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .env_clear()
        .env("SEEK_HOME", root.path.join("home"))
        .env("SEEK_SESSIONS_DIR", root.path.join("sessions"))
        .current_dir(root.project("cwd"))
        .args([
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/completion", server.addr),
            "-json",
            "-p",
            "hello",
        ])
        .args(args)
        .output()
        .unwrap()
}
fn events(output: Output) -> Vec<Value> {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
fn reply() -> Reply {
    Reply::Sse{chunks:vec!["data: {\"choices\":[{\"delta\":{\"content\":\"ack\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":5}}\n\ndata: [DONE]\n\n".into()],delay_ms:0}
}

#[test]
fn restart_uses_latest_or_explicit_session_and_preserves_locked_cost() {
    let root = TempRoot::new("restart");
    let server = MockHttp::start(vec![reply(), reply(), reply()]);
    let store = Store::at(root.path.join("sessions")).unwrap();
    let first = events(invoke(&root, &server, &["-model", "original", "-yolo"]));
    let id = first.last().unwrap()["session_id"].as_str().unwrap();
    let saved = store.load(id).unwrap().session;
    assert_eq!(
        (
            saved.turns,
            saved.committed_message_count,
            saved.usage.prompt_tokens
        ),
        (1, 2, 11)
    );
    assert_eq!(saved.messages.last().unwrap().content, "ack");
    assert!(saved.yolo);
    let mut second = Session::new("inherited", "cwd", "", false, true).unwrap();
    second.effort = "high".into();
    second.usage.prompt_tokens = 77;
    second.cumulative_cost_usd = 42.0;
    let other = second.id.clone();
    store
        .create(second)
        .unwrap()
        .save_atomic_at(saved.updated_at + 3600)
        .unwrap();
    let resumed = events(invoke(&root, &server, &["-continue"]));
    assert_eq!(resumed[0]["model"], "inherited");
    let end = resumed.last().unwrap();
    assert_eq!(end["session_id"], other);
    assert_eq!(end["prompt_tokens"], 88);
    assert_eq!(end["turns"], 1);
    let saved_other = store.load(&other).unwrap().session;
    assert!(saved_other.plan && !saved_other.yolo);
    assert_eq!(saved_other.effort, "high");
    assert!(saved_other.cumulative_cost_usd >= 42.0);
    store
        .open_for_resume(&other)
        .unwrap()
        .writer
        .save_atomic_at(saved.updated_at + 7200)
        .unwrap();
    let resumed = events(invoke(&root, &server, &["-continue", "-resume", id]));
    assert_eq!(resumed[0]["model"], "original");
    let end = resumed.last().unwrap();
    assert_eq!(end["session_id"], id);
    assert_eq!(end["turns"], 1);
    assert_eq!(end["prompt_tokens"], 22);
    assert_eq!(end["completion_tokens"], 10);
    let saved = store.load(id).unwrap().session;
    assert!(saved.yolo);
    assert_eq!((saved.turns, saved.committed_message_count), (2, 4));
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let wire: Value = serde_json::from_str(&requests[2].body).unwrap();
    assert!(
        wire["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "assistant" && m["content"] == "ack")
    );
}
#[test]
fn writer_contention_never_falls_back_to_a_fresh_session() {
    let root = TempRoot::new("writer");
    let server = MockHttp::start(vec![]);
    let store = Store::at(root.path.join("sessions")).unwrap();
    let session = Session::new("local", "cwd", "", false, false).unwrap();
    let id = session.id.clone();
    let writer = store.create(session).unwrap();
    let out = invoke(&root, &server, &["-resume", &id]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("locked"));
    assert!(out.stdout.is_empty());
    assert!(server.requests.lock().unwrap().is_empty());
    assert_eq!(store.list().unwrap().0.len(), 1);
    drop(writer);
    assert!(store.open_for_resume(&id).is_ok());
}
#[test]
fn list_skips_a_corrupt_session_and_warns() {
    let root = TempRoot::new("bad-list");
    let server = MockHttp::start(vec![]);
    let store = Store::at(root.path.join("sessions")).unwrap();
    for corrupt in [false, true] {
        let writer = store
            .create(Session::new("local", "cwd", "", false, false).unwrap())
            .unwrap();
        if corrupt {
            let path = writer.path().to_owned();
            drop(writer);
            fs::write(path, b"{").unwrap();
        }
    }
    let out = invoke(&root, &server, &["-list"]);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 2);
    assert!(stdout.contains("UPDATED (UTC)") && stdout.contains("local"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("skipped unreadable session"));
    assert!(server.requests.lock().unwrap().is_empty());
}

#[test]
#[ignore = "manual only, requires SEEK_SMOKE=1 and DEEPSEEK_API_KEY"]
fn live_deepseek_smoke() {
    assert_eq!(std::env::var("SEEK_SMOKE").as_deref(), Ok("1"));
    let key = std::env::var("DEEPSEEK_API_KEY").unwrap();
    assert!(!key.trim().is_empty());
    let root = TempRoot::new("manual");
    let output = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .env_clear()
        .env("DEEPSEEK_API_KEY", key)
        .env("SEEK_HOME", root.path.join("home"))
        .current_dir(root.project("cwd"))
        .args([
            "-provider",
            "deepseek",
            "-no-save",
            "-no-suggest",
            "-json",
            "-p",
            "Reply with OK.",
        ])
        .output()
        .unwrap();
    assert_eq!(events(output).last().unwrap()["type"], "agent_end");
}

#[path = "support/host.rs"]
mod host;

fn frame(delta: Value, finish: &str) -> Reply {
    let chunk = serde_json::json!({"choices":[{"delta":delta,"finish_reason":finish}]});
    Reply::Sse {
        chunks: vec![format!("data: {chunk}\n\ndata: [DONE]\n\n")],
        delay_ms: 0,
    }
}

fn think_and_predict(enabled: bool) -> Vec<Reply> {
    use serde_json::json;
    let mut script = vec![
        frame(
            json!({"reasoning_content":"kept-on-tool","tool_calls":[{"id":"t","index":0,"type":"function","function":{"name":"think","arguments":"{\"task\":\"compare\"}"}}]}),
            "tool_calls",
        ),
        frame(
            json!({"reasoning_content":"inner reasoning","content":"inner reply"}),
            "stop",
        ),
        frame(
            json!({"reasoning_content":"omit-at-restart","content":"What next?"}),
            "stop",
        ),
    ];
    if enabled {
        script.push(Reply::Json {
            status: 200,
            body: json!({"choices":[{"message":{"role":"assistant","content":"Use Rust"}}]})
                .to_string(),
        });
    }
    script
}
#[test]
fn deepseek_think_streams_and_prediction_only_calibrates_one_request_after_restart() {
    use arbitrate_core::config::{self, Config};
    for mode in ["on", "flag", "config"] {
        let root = TempRoot::new("prediction");
        let store = Store::at(root.path.join("sessions")).unwrap();
        let run = |server: &MockHttp, extra: &[&str]| {
            let mut args = vec!["-provider", "deepseek", "-json", "-tools", "think"];
            args.extend(extra);
            let output = host::command(&root, server, &args)
                .env("DEEPSEEK_API_KEY", "fixture")
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .filter(|s| s.starts_with('{'))
                .map(|s| serde_json::from_str::<Value>(s).unwrap())
                .collect::<Vec<_>>()
        };
        let first = MockHttp::start(think_and_predict(true));
        let rows = run(&first, &["-p", "compare", "-yolo"]);
        let deltas = rows
            .iter()
            .filter(|r| r["type"] == "tool_delta")
            .collect::<Vec<_>>();
        assert_eq!(deltas.len(), 2, "{rows:?}");
        assert_eq!(
            *deltas[0],
            serde_json::json!({"type":"tool_delta","name":"think","id":"t","reasoning":true,"delta":"inner reasoning"})
        );
        assert_eq!(
            *deltas[1],
            serde_json::json!({"type":"tool_delta","name":"think","id":"t","delta":"inner reply"})
        );
        let id = rows.last().unwrap()["session_id"].as_str().unwrap();
        let previous = store.load(id).unwrap().session;
        assert_eq!(previous.messages.last().unwrap().predicted_next, "Use Rust");
        assert_eq!(first.requests.lock().unwrap().len(), 4);
        let enabled = mode == "on";
        if mode == "config" {
            config::save_to(
                &root.path.join("home").join(config::FILENAME),
                &Config {
                    suggest_reply: Some(false),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let second = MockHttp::start(think_and_predict(enabled));
        let mut args = vec!["-resume", id, "-p", "Write a summary"];
        if mode == "flag" {
            args.push("-no-suggest");
        }
        run(&second, &args);
        let requests = second.requests.lock().unwrap();
        assert_eq!(requests.len(), if enabled { 4 } else { 3 });
        assert_eq!(requests[0].body.contains("[calibration]"), enabled);
        assert!(!requests[2].body.contains("[calibration]"));
        assert!(requests[0].body.contains("kept-on-tool"));
        assert!(!requests[0].body.contains("omit-at-restart"));
        assert!(!requests[0].body.contains("predicted_next"));
        let saved = store.load(id).unwrap().session;
        assert!(saved.messages.starts_with(&previous.messages));
        assert_eq!(
            saved.messages.last().unwrap().predicted_next,
            if enabled { "Use Rust" } else { "" }
        );
    }
}
