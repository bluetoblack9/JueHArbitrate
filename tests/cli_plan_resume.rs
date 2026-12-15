mod support;

use std::fs;
use std::process::Output;

use arbitrate_core::types::{Message, ToolCall};
use arbitrate_state::session::{Session, Store};
use arbitrate_tools::tools::plan::{RecoveryDecision, reconstruct_workflow};
use serde_json::Value;
use support::{
    TempRoot,
    mock_http::{MockHttp, Reply},
};

fn assistant(calls: &[(&str, &str, &str)]) -> Message {
    Message {
        role: "assistant".into(),
        tool_calls: calls
            .iter()
            .map(|&(id, name, args)| ToolCall {
                id: id.into(),
                name: name.into(),
                kind: "function".into(),
                arguments: args.into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn result(id: &str, name: &str, content: &str) -> Message {
    Message {
        role: "tool".into(),
        tool_call_id: id.into(),
        name: name.into(),
        content: content.into(),
        ..Default::default()
    }
}

fn new_reply() -> Reply {
    Reply::Sse {
        chunks: vec!["data: {\"choices\":[{\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into()],
        delay_ms: 0,
    }
}

fn run(root: &TempRoot, server: &MockHttp, id: &str, flags: &[&str]) -> Output {
    let mut command = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
    command
        .current_dir(root.project("workspace"))
        .env("SEEK_HOME", root.user_root())
        .env_remove("SEEK_SESSIONS_DIR")
        .args(["-provider", "compatible", "-base-url"])
        .arg(format!("http://{}/chat", server.addr))
        .args([
            "-model",
            "local",
            "-p",
            "continue the work",
            "-json",
            "-resume",
            id,
        ])
        .args(flags);
    command.output().unwrap()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
}

fn modes_and_messages(server: &MockHttp) -> Vec<Vec<Value>> {
    server
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            body["messages"].as_array().unwrap().clone()
        })
        .collect()
}

const FIRST_STEPS: &str = r#"{"steps":["first","second"]}"#;
const NEW_STEPS: &str = r#"{"steps":["new","next"]}"#;

#[test]
fn selective_repair_preserves_plan_decisions_across_reopens_and_no_save() {
    for (decision_text, decision, expected_mode) in [
        (
            "[plan: approved]",
            RecoveryDecision::Execute,
            "plan-execute",
        ),
        (
            "[plan: adjust requested]",
            RecoveryDecision::Analyze,
            "plan-analyze",
        ),
        ("[plan: cancelled]", RecoveryDecision::Exit, "yolo"),
        (
            "[plan: approved]\n[plan: replay] malformed",
            RecoveryDecision::Analyze,
            "plan-analyze",
        ),
    ] {
        let root = TempRoot::new("plan-resume");
        let project = root.project_canonical("workspace");
        let store = Store::at(root.user_root().join("sessions")).unwrap();
        let session = Session::new("prior", project.to_str().unwrap(), "", true, true).unwrap();
        let id = session.id.clone();
        let mut writer = store.create(session).unwrap();
        let durable = result("decision", "propose", decision_text);
        for message in [
            assistant(&[("first", "propose", FIRST_STEPS)]),
            result("first", "propose", "[plan: approved]"),
            assistant(&[
                ("decision", "propose", NEW_STEPS),
                ("ambiguous", "propose", FIRST_STEPS),
                ("ambiguous", "read", "{}"),
                ("unfinished", "read", "{}"),
            ]),
            durable.clone(),
            result("ambiguous", "propose", "[plan: cancelled]"),
        ] {
            writer.append_message(message).unwrap();
        }
        writer.save_atomic().unwrap();
        // A complete, uncommitted pair must never participate in replay.
        writer
            .append_message(assistant(&[("tail", "propose", FIRST_STEPS)]))
            .unwrap();
        writer
            .append_message(result("tail", "propose", "[plan: approved]"))
            .unwrap();
        let path = writer.path().to_owned();
        let original = fs::read(&path).unwrap();
        drop(writer);

        let server = MockHttp::start(vec![new_reply(), new_reply(), new_reply()]);
        let no_save = run(&root, &server, &id, &["-no-save"]);
        assert_success(&no_save);
        assert_eq!(fs::read(&path).unwrap(), original);

        let first = run(&root, &server, &id, &[]);
        assert_success(&first);
        assert!(String::from_utf8_lossy(&first.stderr).contains("repaired"));
        let saved = store.load(&id).unwrap().session;
        assert_eq!(reconstruct_workflow(&saved.messages).decision, decision);
        assert_eq!(saved.messages[2].tool_calls.len(), 1);
        assert_eq!(saved.messages[3], durable);
        let second = run(&root, &server, &id, &[]);
        assert_success(&second);
        assert!(!String::from_utf8_lossy(&second.stderr).contains("repaired"));
        for messages in modes_and_messages(&server) {
            let system = messages[0]["content"].as_str().unwrap();
            assert!(system.contains(expected_mode), "{system}");
            assert!(
                messages
                    .iter()
                    .any(|message| message["tool_call_id"] == "decision")
            );
            for id in ["unfinished", "ambiguous", "tail"] {
                assert!(!messages.iter().any(|message| message["tool_call_id"] == id));
                assert!(
                    !messages
                        .iter()
                        .filter_map(|message| message["tool_calls"].as_array())
                        .flatten()
                        .any(|call| call["id"] == id)
                );
            }
        }
    }
}

#[test]
fn explicit_plan_over_approved_resume_blocks_yolo_writes() {
    let root = TempRoot::new("explicit-plan-resume");
    let project = root.project_canonical("workspace");
    let store = Store::at(root.user_root().join("sessions")).unwrap();
    let session = Session::new("prior", project.to_str().unwrap(), "", true, true).unwrap();
    let id = session.id.clone();
    let mut writer = store.create(session).unwrap();
    writer
        .append_message(assistant(&[("first", "propose", FIRST_STEPS)]))
        .unwrap();
    writer
        .append_message(result("first", "propose", "[plan: approved]"))
        .unwrap();
    writer.save_atomic().unwrap();
    drop(writer);

    let tool_reply = Reply::Sse {
        chunks: vec![concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"write1\",\"type\":\"function\",",
            "\"function\":{\"name\":\"write\",\"arguments\":\"{\\\"path\\\":\\\"created\\\",\\\"content\\\":\\\"text\\\"}\"}}]},",
            "\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n"
        ).into()],
        delay_ms: 0,
    };
    let server = MockHttp::start(vec![tool_reply, new_reply()]);
    let output = run(&root, &server, &id, &["-plan"]);
    assert_success(&output);
    assert!(!project.join("created").exists());
    let requests = modes_and_messages(&server);
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0][0]["content"]
            .as_str()
            .unwrap()
            .contains("plan-analyze")
    );
    let tool_result = requests[1]
        .iter()
        .find(|message| message["tool_call_id"] == "write1")
        .unwrap();
    assert!(
        tool_result["content"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("denied"),
        "{tool_result:?}"
    );
}

#[test]
fn repair_persists_a_changed_call_list_without_dropping_messages() {
    let root = TempRoot::new("repair-calls-only");
    let project = root.project_canonical("workspace");
    let store = Store::at(root.user_root().join("sessions")).unwrap();
    let session = Session::new("prior", project.to_str().unwrap(), "", true, true).unwrap();
    let id = session.id.clone();
    let mut writer = store.create(session).unwrap();
    writer
        .append_message(assistant(&[
            ("first", "propose", FIRST_STEPS),
            ("orphan", "read", "{}"),
        ]))
        .unwrap();
    let approval = result("first", "propose", "[plan: approved]");
    writer.append_message(approval.clone()).unwrap();
    writer.save_atomic().unwrap();
    drop(writer);

    let server = MockHttp::start(vec![new_reply()]);
    let output = run(&root, &server, &id, &[]);
    assert_success(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("repaired tool history"));
    let saved = store.load(&id).unwrap().session;
    assert_eq!(
        saved.messages[0],
        assistant(&[("first", "propose", FIRST_STEPS)])
    );
    assert_eq!(saved.messages[1], approval);
}

#[cfg(unix)]
#[test]
fn failed_repair_save_stops_before_contacting_the_provider() {
    use std::os::unix::fs::PermissionsExt;

    let root = TempRoot::new("failed-repair");
    let project = root.project_canonical("workspace");
    let dir = root.user_root().join("sessions");
    let store = Store::at(&dir).unwrap();
    let session = Session::new("prior", project.to_str().unwrap(), "", true, true).unwrap();
    let id = session.id.clone();
    let mut writer = store.create(session).unwrap();
    writer
        .append_message(assistant(&[
            ("first", "propose", FIRST_STEPS),
            ("orphan", "read", "{}"),
        ]))
        .unwrap();
    writer
        .append_message(result("first", "propose", "[plan: approved]"))
        .unwrap();
    writer.save_atomic().unwrap();
    let path = writer.path().to_owned();
    let original = fs::read(&path).unwrap();
    drop(writer);

    let restore = fs::metadata(&dir).unwrap().permissions();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let probe = dir.join("writability-test");
    if fs::write(&probe, b"").is_ok() {
        // Privileged runners can create files despite this directory mode.
        fs::set_permissions(&dir, restore).unwrap();
        fs::remove_file(probe).unwrap();
        return;
    }
    let server = MockHttp::start(vec![new_reply()]);
    let output = run(&root, &server, &id, &[]);
    fs::set_permissions(&dir, restore).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("session I/O error"));
    assert!(server.requests.lock().unwrap().is_empty());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(store.open_for_resume(&id).is_ok());
}

#[test]
fn ordinary_history_with_empty_tool_content_is_rewritten() {
    let root = TempRoot::new("repair-empty-tool-result");
    let project = root.project_canonical("workspace");
    let store = Store::at(root.user_root().join("sessions")).unwrap();
    let session = Session::new("prior", project.to_str().unwrap(), "", false, false).unwrap();
    let id = session.id.clone();
    let mut writer = store.create(session).unwrap();
    writer
        .append_message(assistant(&[("read", "read", "{}")]))
        .unwrap();
    writer.append_message(result("read", "read", "")).unwrap();
    writer.save_atomic().unwrap();
    drop(writer);

    let server = MockHttp::start(vec![new_reply()]);
    let output = run(&root, &server, &id, &[]);
    assert_success(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("repaired tool history"));
    let saved = store.load(&id).unwrap().session;
    assert_eq!(saved.messages[1].content, "(no output)");
    assert!(modes_and_messages(&server)[0].iter().any(|message| {
        message["tool_call_id"] == "read" && message["content"] == "(no output)"
    }));
}
