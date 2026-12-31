#[path = "support/host.rs"]
mod host;
mod support;
use arbitrate_core::paths::Paths;
use serde_json::json;
use std::{
    fs,
    time::{Duration, Instant},
};
use support::{
    TempRoot,
    mock_http::{MockHttp, Reply},
    snapshot_tree,
};

#[test]
fn interactive_entry_runs_commands_and_shuts_down_without_writing_ephemeral_state() {
    let root = TempRoot::new("inline-no-save");
    let server = MockHttp::start(vec![]);
    let out = host::command(&root, &server, &["-no-save", "-provider", "openai"])
        .env("OPENAI_API_KEY", "fixture")
        .env("TEST_TTY", "1")
        .env(
            "TEST_INPUT",
            "@scrollback\n/model refresh\n/diagnose\n/skills --used\n/exit",
        )
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(!err.contains("--resume"));
    let screen = String::from_utf8(out.stdout).unwrap();
    assert!(
        screen.contains("model refresh requires OpenCode"),
        "{screen}"
    );
    assert!(!root.path.join("home").exists());
    assert!(!root.path.join("sessions").exists());
    assert!(!root.project("cwd").join(".arbitrate").exists());
    assert!(server.requests.lock().unwrap().is_empty());
}

#[test]
fn interactive_bad_config_uses_environment_and_never_rewrites_invalid_bytes() {
    let root = TempRoot::new("inline-bad-config");
    let server = MockHttp::start(vec![]);
    let home = root.path.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.json"), b"{").unwrap();
    let out = host::command(&root, &server, &[])
        .env("OPENAI_API_KEY", "fixture")
        .env("TEST_TTY", "1")
        .env("TEST_INPUT", "@scrollback\n/diagnose\n/exit")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(err.contains("arbitrate --resume"), "{err}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    for text in [
        "provider: OpenAI",
        "config unavailable",
        "Redact sensitive paths",
    ] {
        assert!(stdout.contains(text), "{stdout}");
    }
    assert_eq!(std::fs::read(home.join("config.json")).unwrap(), b"{");
}

fn reply() -> support::mock_http::Reply {
    support::mock_http::Reply::Sse{chunks:vec!["data: {\"choices\":[{\"delta\":{\"content\":\"reply\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into()],delay_ms:0}
}

fn goal_verdict(met: bool, reason: &str) -> Reply {
    let verdict = json!({ "met": met, "reason": reason, "hint": "" });
    Reply::Json {
        status: 200,
        body: json!({
            "choices": [{
                "message": { "role": "assistant", "content": verdict.to_string() },
                "finish_reason": "stop"
            }]
        })
        .to_string(),
    }
}

#[test]
fn interactive_goal_judges_the_work_and_clears_the_persisted_condition() {
    let root = TempRoot::new("inline-goal");
    let server = MockHttp::start(vec![reply(), goal_verdict(true, "the fixture is ready")]);
    let output = host::command(&root, &server, &["-provider", "deepseek"])
        .env("DEEPSEEK_API_KEY", "fixture")
        .env("TEST_TTY", "1")
        .env(
            "TEST_INPUT",
            "@scrollback\n/goal get the fixture ready\n/exit",
        )
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    let screen = String::from_utf8(output.stdout).unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "{screen}");
    let work: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(work["stream"], true);
    assert!(
        work["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .starts_with("get the fixture ready")
    );
    let judge: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_ne!(judge["stream"], true);
    assert_eq!(judge["model"], work["model"]);
    let messages = judge["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(
        messages[1]["content"],
        "GOAL CONDITION:\nget the fixture ready\n\nLATEST TURN'S WORK (tools run this turn: 0):\nreply"
    );
    assert!(screen.contains("goal met after 1 turn(s)"), "{screen}");
    assert!(screen.contains("the fixture is ready"), "{screen}");
    let id = stderr
        .split("arbitrate --resume ")
        .nth(1)
        .unwrap()
        .split(')')
        .next()
        .unwrap();
    let store = arbitrate_state::session::Store::at(root.path.join("sessions")).unwrap();
    let saved = store.load(id).unwrap().session;
    assert!(saved.goal.is_empty());
    assert_eq!(saved.turns, 1);
    assert_eq!(
        saved
            .messages
            .iter()
            .map(|message| message.role.as_str())
            .collect::<Vec<_>>(),
        ["user", "assistant"]
    );
}

#[test]
fn interactive_goal_clear_removes_a_saved_condition_without_a_judge() {
    use arbitrate_state::session::{Session, Store};

    let root = TempRoot::new("inline-goal-no-judge");
    let server = MockHttp::start(vec![]);
    let cwd = root.project_canonical("cwd");
    let store = Store::at(root.path.join("sessions")).unwrap();
    let mut session = Session::new("fixture", cwd.to_str().unwrap(), "", false, false).unwrap();
    session.goal = "retain until explicitly cleared".into();
    let id = session.id.clone();
    drop(store.create(session).unwrap());

    let output = host::command(&root, &server, &["-provider", "openai", "-resume", &id])
        .env("OPENAI_API_KEY", "fixture")
        .env("TEST_TTY", "1")
        .env("TEST_INPUT", "@scrollback\n/goal clear\n/exit")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let screen = String::from_utf8(output.stdout).unwrap();
    assert!(screen.contains("goal cleared"), "{screen}");
    assert!(server.requests.lock().unwrap().is_empty());
    assert!(store.load(&id).unwrap().session.goal.is_empty());
}

#[test]
fn interactive_goal_resumes_from_an_empty_transcript() {
    use arbitrate_state::session::{Session, Store};

    for no_save in [false, true] {
        let root = TempRoot::new("inline-goal-resume");
        let server = MockHttp::start(vec![reply(), goal_verdict(true, "verified")]);
        let cwd = root.project_canonical("cwd");
        let store = Store::at(root.path.join("sessions")).unwrap();
        let condition = "verify the saved fixture";
        let mut session =
            Session::new("deepseek-v4-flash", cwd.to_str().unwrap(), "", false, false).unwrap();
        session.goal = condition.into();
        let id = session.id.clone();
        drop(store.create(session).unwrap());
        let mut args = vec!["-provider", "deepseek", "-resume", &id];
        if no_save {
            args.push("-no-save");
        }

        let output = host::command(&root, &server, &args)
            .env("DEEPSEEK_API_KEY", "fixture")
            .env("TEST_TTY", "1")
            .env("TEST_INPUT", "@scrollback\n/goal\n/exit")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let screen = String::from_utf8(output.stdout).unwrap();
        assert!(
            screen.contains("resuming goal: verify the saved fixture"),
            "{screen}"
        );
        assert!(screen.contains("goal met after 1 turn(s)"), "{screen}");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "{screen}");
        let saved = store.load(&id).unwrap().session;
        if no_save {
            assert_eq!(saved.goal, condition);
            assert!(saved.messages.is_empty());
        } else {
            assert!(saved.goal.is_empty());
            assert_eq!(saved.turns, 1);
        }
    }
}

fn goal_tool_reply(id: &str, content: &[String]) -> Reply {
    let chunks = content.iter().map(|line| {
        let delta = json!({"choices": [{"delta": {"content": line}}]});
        format!("data: {delta}\n\n")
    });
    let last = json!({
        "choices": [{
            "delta": {"tool_calls": [{
                "index": 0, "id": id, "type": "function",
                "function": {"name": "read", "arguments": r#"{"path":"fixture.txt"}"#}
            }]},
            "finish_reason": "tool_calls"
        }]
    });
    Reply::Sse {
        chunks: chunks
            .chain([format!("data: {last}\n\ndata: [DONE]\n\n")])
            .collect(),
        delay_ms: 0,
    }
}

#[test]
fn interactive_goal_uses_last_nonempty_chunked_text_and_resets_between_work_rounds() {
    let root = TempRoot::new("inline-goal-text");
    fs::write(root.project("cwd").join("fixture.txt"), "read fixture").unwrap();
    let content: Vec<_> = (0..36)
        .map(|i| format!("work evidence line {i}\n"))
        .collect();
    let server = MockHttp::start(vec![
        goal_tool_reply("read-first", &content),
        goal_tool_reply("read-last", &[]),
        goal_verdict(false, "read one more time"),
        goal_tool_reply("read-again", &[]),
        goal_tool_reply("read-final", &[]),
        goal_verdict(true, "verified both rounds"),
    ]);
    let output = host::command(
        &root,
        &server,
        &["-provider", "deepseek", "-max-turns", "2"],
    )
    .env("DEEPSEEK_API_KEY", "fixture")
    .env("TEST_TTY", "1")
    .env("TEST_INPUT", "@scrollback\n/goal verify the fixture\n/exit")
    .output()
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    let screen = String::from_utf8(output.stdout).unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 6, "{screen}");
    let body = |i: usize| serde_json::from_str::<serde_json::Value>(&requests[i].body).unwrap();
    assert_eq!(
        body(2)["messages"][1]["content"],
        format!(
            "GOAL CONDITION:\nverify the fixture\n\nLATEST TURN'S WORK (tools run this turn: 2):\n{}",
            content.concat().trim_end()
        )
    );
    assert_eq!(
        body(5)["messages"][1]["content"],
        "GOAL CONDITION:\nverify the fixture\n\nLATEST TURN'S WORK (tools run this turn: 2):\n(the latest turn produced no text output)"
    );
    let next = body(3);
    assert!(
        next["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .starts_with(
                "The goal is NOT yet met: verify the fixture\nWhy not: read one more time\nKeep working toward the goal."
            )
    );
    assert!(screen.contains("goal met after 2 turn(s)"), "{screen}");
}

#[test]
fn model_refresh_updates_the_next_picker_and_preserves_it_on_failure() {
    use arbitrate_llm::opencatalog;
    use support::mock_http::Reply;

    let root = TempRoot::new("inline-model-refresh");
    // A fresh cache prevents startup discovery from consuming a manual refresh.
    let paths = arbitrate_core::paths::Paths::from_root(root.path.join("home"));
    let path = opencatalog::cache_path(&paths);
    let mut cached = opencatalog::embedded();
    cached.fetched_at = Some(arbitrate_state::atomic::unix_now_secs() as u64);
    opencatalog::save_cached(&path, &cached).unwrap();
    let before = std::fs::read(&path).unwrap();
    let catalog = MockHttp::start(vec![
        Reply::Json {
            status: 200,
            body: r#"{"data":[{"id":"new-chat","type":"chat","api":{"chat-completions":{}}}]}"#
                .into(),
        },
        Reply::Json {
            status: 401,
            body: "{}".into(),
        },
    ]);
    let inference = MockHttp::start(vec![reply(), reply(), reply(), reply()]);
    // A blank line accepts the highlighted row. Probe the active model before
    // each picker so a stale selection cannot mask a lost catalogue.
    let script = "@scrollback\n/model ReFrEsH\nbefore picking\n/model\n\nafter picking\n\
                  /model initial\n/model refresh\nbefore retrying picker\n/model\n\nafter failure\n/exit";
    let output = host::command(
        &root,
        &inference,
        &[
            "-provider",
            "opencode",
            "-model",
            "initial",
            "-no-save",
            "-no-suggest",
        ],
    )
    .env("OPENCODE_API_KEY", "fixture")
    .env("SEEK_OPENCODE_CATALOG", "1")
    .env("TEST_CATALOG", format!("http://{}/models", catalog.addr))
    .env("TEST_TTY", "1")
    .env("TEST_INPUT", script)
    .output()
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    let screen = String::from_utf8(output.stdout).unwrap();
    assert!(
        screen.contains("refreshed 1") && screen.contains("401"),
        "{screen}"
    );
    assert_eq!(catalog.requests.lock().unwrap().len(), 2);
    let requests = inference.requests.lock().unwrap();
    let expected_models = ["initial", "new-chat", "initial", "new-chat"];
    assert_eq!(requests.len(), expected_models.len(), "{screen}");
    for (request, expected) in requests.iter().zip(expected_models) {
        let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body["model"], expected, "{screen}");
    }
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn interactive_dialogue_changes_model_and_forks_the_committed_history() {
    let root = TempRoot::new("inline-fork");
    let server = MockHttp::start(vec![reply(), reply()]);
    let out = host::command(&root, &server, &["-provider", "openai", "-model", "first"])
        .env("OPENAI_API_KEY", "fixture")
        .env("TEST_TTY", "1")
        .env("TEST_INPUT", "before\n/branch\n/model second\nafter\n/exit")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "{err}");
    for (req, model) in requests.iter().zip(["first", "second"]) {
        let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body["model"], model);
    }
    let id = err
        .split("arbitrate --resume ")
        .nth(1)
        .unwrap()
        .split(')')
        .next()
        .unwrap();
    let store = arbitrate_state::session::Store::at(root.path.join("sessions")).unwrap();
    let child = store.load(id).unwrap().session;
    assert_eq!(child.model, "second");
    assert_eq!(child.turns, 1);
    let parent = store.load(&child.parent_id).unwrap().session;
    assert_eq!(parent.model, "first");
    assert_eq!(parent.turns, 1);
    assert!(child.messages.starts_with(&parent.messages));
    assert!(store.open_for_resume(id).is_ok());
}

#[test]
fn inline_setup_persists_only_the_selected_provider_and_preserves_chat_history() {
    let root = TempRoot::new("inline-setup");
    let server = MockHttp::start(vec![reply()]);
    let out = host::command(&root, &server, &["-provider", "openai"])
        .env("OPENAI_API_KEY", "fixture")
        .env("TEST_TTY", "1")
        .env(
            "TEST_INPUT",
            "/lang zh\n/setup\n\nfixture-private-key\nmessage\n/exit",
        )
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let cfg = arbitrate_core::config::load_from(&root.path.join("home/config.json")).unwrap();
    assert_eq!(cfg.language, "zh");
    assert_eq!(cfg.providers["openai"].api_key, "fixture-private-key");
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].body.contains("fixture-private-key"));
    assert!(!err.contains("fixture-private-key"));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("fixture-private-key"));
}

#[test]
fn first_run_deepseek_ping_and_continue_use_only_the_host_endpoint() {
    use std::{io::Write, process::Stdio};
    let root = TempRoot::new("inline-ping");
    let server=MockHttp::start(vec![support::mock_http::Reply::Json{status:200,body:r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#.into()},reply()]);
    let mut cmd = host::command(&root, &server, &["-theme", "light", "-plan"]);
    let mut child = cmd
        .env("TEST_TTY", "1")
        .env("TEST_INPUT", "hello\n/exit")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"1\nsk-private-fixture\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && err.contains("  ok."), "{err}");
    assert!(!err.contains("sk-private-fixture"));
    let cfg = arbitrate_core::config::load_from(&root.path.join("home/config.json")).unwrap();
    assert_eq!(cfg.default_provider, "deepseek");
    let next = host::command(&root, &server, &["-continue", "-theme", "dark"])
        .env("TEST_TTY", "1")
        .output()
        .unwrap();
    assert!(next.status.success(), "{next:?}");
    let err = String::from_utf8_lossy(&next.stderr);
    assert!(!err.contains("arbitrate setup"));
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let ping: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(ping["max_tokens"], 1);
    assert_eq!(ping["messages"][0]["content"], "ping");
    assert!(requests[1].body.contains("hello"));
}

const DISTILL_MODEL: &str = "deepseek-v4-pro";
const SKILL_NAME: &str = "reconcile-widget-inventory";
const EVIDENCE: &str = "Compare serialized widget counts with the shipping manifest.";
const SKILL_BODY: &str = "Count each widget and compare the total with the shipping manifest.";
const MEMORY_NAME: &str = "inventory-manifest-location";
const MEMORY_BODY: &str = "The shipping team stores manifests in the blue cabinet.";

struct DistillFixture {
    root: TempRoot,
    paths: arbitrate_core::paths::Paths,
    project: std::path::PathBuf,
    session_id: String,
}

impl DistillFixture {
    fn new() -> Self {
        use arbitrate_core::types::{Message, ToolCall};
        use arbitrate_state::session::{Session, Store};

        let root = TempRoot::new("inline-distill");
        let project = root.project_canonical("cwd");
        let paths = arbitrate_core::paths::Paths::from_root(root.path.join("home"));
        let now = arbitrate_state::atomic::unix_now_secs();
        let mut session = Session::new_at(
            "deepseek-flash",
            project.to_str().unwrap(),
            "",
            false,
            false,
            now,
        )
        .unwrap();
        for step in 0..10 {
            session.messages.push(Message {
                role: "user".into(),
                content: format!("{EVIDENCE} Step {step}."),
                ..Default::default()
            });
            if step < 3 {
                let id = format!("read-{step}");
                session.messages.push(Message {
                    role: "assistant".into(),
                    tool_calls: vec![ToolCall {
                        id: id.clone(),
                        kind: "function".into(),
                        name: "read".into(),
                        arguments: "{}".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                });
                session.messages.push(Message {
                    role: "tool".into(),
                    tool_call_id: id,
                    content: "inventory report".into(),
                    ..Default::default()
                });
            }
            session.messages.push(Message {
                role: "assistant".into(),
                content: format!("Step {step} verified."),
                ..Default::default()
            });
        }
        let session_id = session.id.clone();
        Store::at(root.path.join("sessions"))
            .unwrap()
            .create_committed_at(session, now)
            .unwrap();
        Self {
            root,
            paths,
            project,
            session_id,
        }
    }

    fn run(&self, server: &MockHttp, script: &str) -> String {
        let mut child = host::command(
            &self.root,
            server,
            &[
                "-provider",
                "deepseek",
                "-resume",
                &self.session_id,
                "-no-suggest",
            ],
        )
        .env("DEEPSEEK_API_KEY", "fixture")
        .env("SEEK_AUTO_DISTILL", "0")
        // Keep independent SessionStart cadence writes out of the /distill snapshot.
        .env("SEEK_AUTO_DREAM", "0")
        .env("SEEK_SKILL_DISTILL_MODEL", DISTILL_MODEL)
        .env("TEST_TTY", "1")
        .env("TEST_INPUT", script)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
        let mut stdout_pipe = child.stdout.take().unwrap();
        let mut stderr_pipe = child.stderr.take().unwrap();
        let stdout_task = std::thread::spawn(move || {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut stdout_pipe, &mut buf).unwrap();
            buf
        });
        let stderr_task = std::thread::spawn(move || {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut stderr_pipe, &mut buf).unwrap();
            buf
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let status = child.wait().unwrap();
                let stdout = String::from_utf8_lossy(&stdout_task.join().unwrap()).into_owned();
                let stderr = String::from_utf8_lossy(&stderr_task.join().unwrap()).into_owned();
                panic!(
                    "script timed out: {script:?}\nstatus: {status:?}\nstdout: {stdout}\nstderr: {stderr}\nrequests: {}",
                    server.requests.lock().unwrap().len()
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let stdout = stdout_task.join().unwrap();
        let stderr = stderr_task.join().unwrap();
        assert!(
            status.success(),
            "status: {status:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        String::from_utf8(stdout).unwrap()
    }

    fn distill_state(&self) -> std::collections::BTreeMap<std::path::PathBuf, support::FsEntry> {
        let mut state = support::snapshot_tree(self.paths.root()).unwrap();
        // Opening a writable project refreshes its manifest timestamp on every launch.
        let manifest = self
            .paths
            .projects()
            .join(self.project_memory().id())
            .join("memory/manifest.json");
        state.remove(manifest.strip_prefix(self.paths.root()).unwrap());
        state
    }

    fn project_memory(&self) -> arbitrate_state::memory::ProjectMemory {
        arbitrate_state::memory::ProjectMemory::load_read_only(&self.paths, &self.project)
            .unwrap()
            .unwrap()
    }
}

fn distill_server() -> MockHttp {
    use serde_json::{Value, json};
    use support::mock_http::Reply;
    MockHttp::start_with(|request| {
        let body: Value = serde_json::from_str(&request.body).unwrap();
        let system = body["messages"][0]["content"].as_str().unwrap();
        let user = body["messages"][1]["content"].as_str().unwrap();
        let content = if system.contains("skill-distillation engine") && user.contains(EVIDENCE) {
            json!([{
                "name": SKILL_NAME,
                "description": "Reconcile serialized widget counts before closing a shipment.",
                "body": SKILL_BODY,
                "evidence": [EVIDENCE],
            }])
        } else if system.contains("session-distillation engine") && user.contains(EVIDENCE) {
            json!([{
                "name": MEMORY_NAME,
                "tagline": "Where to find the shipping manifests",
                "content": MEMORY_BODY,
                "tags": ["shipping"],
            }])
        } else {
            return Reply::Json {
                status: 400,
                body: "{}".into(),
            };
        };
        Reply::Json {
            status: 200,
            body: json!({
                "id": "fixture",
                "model": body["model"],
                "choices": [{"index": 0, "message": {"role": "assistant", "content": content.to_string()}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 3, "total_tokens": 13}
            })
            .to_string(),
        }
    })
}

#[test]
fn interactive_distill_dry_run_extracts_skills_without_writing() {
    let fixture = DistillFixture::new();
    let server = distill_server();
    fixture.run(&server, "/exit");
    let before = fixture.distill_state();
    let project_before = support::snapshot_tree(&fixture.project);

    let stdout = fixture.run(&server, "@scrollback\n/distill --dry-run\n/exit");

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(request["model"], DISTILL_MODEL);
    assert!(requests[0].body.contains("skill-distillation engine"));
    assert!(
        stdout.contains("dry-run done: 1 draft(s) would be produced"),
        "{stdout}"
    );
    assert!(stdout.contains(SKILL_BODY), "{stdout}");
    assert_eq!(fixture.distill_state(), before);
    assert_eq!(support::snapshot_tree(&fixture.project), project_before);
}

#[test]
fn interactive_distill_saves_confirmed_memory_and_a_reviewable_skill_draft() {
    use arbitrate_state::skillmgr::DraftStore;

    let fixture = DistillFixture::new();
    let server = distill_server();
    let start = arbitrate_state::atomic::unix_now_secs();
    fixture.run(&server, "/distill\n@key y\n@key y\n/exit");

    let project = fixture.project_memory();
    let memory = project
        .get(MEMORY_NAME)
        .expect("confirmed memory was not saved");
    assert_eq!(memory.content, MEMORY_BODY);
    assert!(!memory.auto_sourced);
    let read = DraftStore::new(fixture.paths.user_skills(), None)
        .read_draft(SKILL_NAME)
        .expect("confirmed skill draft was not saved");
    let parsed = arbitrate_state::skill::parse(&read.md, "draft").unwrap();
    assert_eq!(parsed.body.trim(), SKILL_BODY);
    let side = read.side.unwrap();
    assert_eq!(side.status, "reviewable");
    assert_eq!(side.recurrence, 1);
    assert_eq!(side.suggested_scope, "project");
    assert_eq!(side.evidence, [EVIDENCE]);
    assert_eq!(side.sources.len(), 1);
    assert_eq!(side.sources[0].session_id, fixture.session_id);
    assert_eq!(side.sources[0].project_id, project.id());
    assert!((start..=arbitrate_state::atomic::unix_now_secs()).contains(&side.sources[0].at));
    assert_eq!(side.created_at, side.sources[0].at);
    assert_eq!(side.updated_at, side.created_at);
    let generator = side.generator.unwrap();
    assert_eq!(generator.model, DISTILL_MODEL);
    assert_eq!(
        generator.prompt_rev,
        arbitrate_agent::skilldistill::PROMPT_REV
    );
    assert_eq!(side.filter_trace.len(), 1);
    assert_eq!(side.filter_trace[0].stage, "L2");
    assert_eq!(side.filter_trace[0].verdict, "PASS");
    assert!(!fixture.paths.user_skills().join(SKILL_NAME).exists());
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[test]
fn worktrees_reports_git_error_in_scrollback() {
    let root = TempRoot::new("inline-worktrees");
    let server = MockHttp::start(vec![]);
    let out = host::command(&root, &server, &["-no-save", "-provider", "openai"])
        .env("OPENAI_API_KEY", "fixture")
        .env("TEST_TTY", "1")
        .env("TEST_INPUT", "@scrollback\n/worktrees ignored\n/exit")
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    let screen = String::from_utf8(out.stdout).unwrap();
    assert!(!screen.contains("unavailable"), "{screen}");
    assert!(
        screen.contains("/worktrees: git worktree:") && screen.contains("not a git repository"),
        "{screen}"
    );
}

#[test]
fn worktrees_renders_managed_worktree_table_end_to_end() {
    let root = TempRoot::new("inline-worktrees-table");
    let cwd = root.project_canonical("cwd");
    let paths = arbitrate_core::paths::Paths::from_root(root.path.join("home"));
    for args in [
        &["init", "-b", "main"][..],
        &["commit", "--allow-empty", "-m", "initial"],
    ] {
        let out = support::isolated_command("git")
            .current_dir(&cwd)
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
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let wt = rt.block_on(async {
        let mgr = arbitrate_tools::worktree::Manager::new(&paths, &cwd).unwrap();
        let (_, cancel) = arbitrate_tools::cancel::CancelSource::new();
        mgr.create("tui-branch", "", &cancel).await.unwrap()
    });

    let server = MockHttp::start(vec![]);
    let out = host::command(&root, &server, &["-no-save", "-provider", "openai"])
        .env("OPENAI_API_KEY", "fixture")
        .env("TEST_TTY", "1")
        .env("TEST_INPUT", "@scrollback\n/worktrees\n/exit")
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.stderr);
    let screen = String::from_utf8(out.stdout).unwrap();
    assert!(screen.contains("WT-ID"), "{screen}");
    assert!(screen.contains(&wt.id), "{screen}");
    assert!(screen.contains("tui-branch"), "{screen}");
    assert!(screen.contains("arbitrate worktree gc"), "{screen}");
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn seed_session_with_subagent(
    root: &TempRoot,
    description: &str,
    child_prompt: &str,
    background: bool,
) -> String {
    use serde_json::Value;

    let cwd = root.project_canonical("cwd");
    let home = root.path.join("home");
    let sessions = root.path.join("sessions");
    let paths = Paths::from_root(&home);
    let index_path = paths.subagents_index(&cwd);
    let before_count = fs::read_to_string(&index_path)
        .map(|s| s.lines().count())
        .unwrap_or(0);

    let desc_srv = description.to_owned();
    let child_prompt_srv = child_prompt.to_owned();
    let index_srv = index_path.clone();
    let server = MockHttp::start_with(move |recorded| {
        let req: Value = serde_json::from_str(&recorded.body).unwrap();
        let has_tool = req["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool");
        let msg_str = req["messages"].to_string();
        let sse = |delta: Value, finish: &str| {
            let ev = json!({"choices":[{"delta":delta,"finish_reason":finish}],
                "usage":{"prompt_tokens":7,"completion_tokens":2,"total_tokens":9}});
            Reply::Sse {
                chunks: vec![format!("data: {ev}\n\ndata: [DONE]\n\n")],
                delay_ms: 0,
            }
        };
        if !has_tool && msg_str.contains(&child_prompt_srv) && !msg_str.contains("seed parent") {
            sse(
                json!({"content": format!("{desc_srv} child result")}),
                "stop",
            )
        } else if !has_tool && msg_str.contains("seed parent") {
            sse(
                json!({"tool_calls":[{
                    "index":0,
                    "id":"seed-agent",
                    "type":"function",
                    "function":{
                        "name":"agent",
                        "arguments":json!({
                            "description": desc_srv,
                            "prompt": child_prompt_srv,
                            "run_in_background": background
                        }).to_string()
                    }
                }]}),
                "tool_calls",
            )
        } else {
            if background {
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    if let Ok(raw) = fs::read_to_string(&index_srv) {
                        let done = raw
                            .lines()
                            .skip(before_count)
                            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                            .any(|v| v["event"] == "completed");
                        if done {
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            sse(json!({"content": "seed parent done"}), "stop")
        }
    });

    let out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", &home)
        .env("SEEK_SESSIONS_DIR", &sessions)
        .env("SEEK_OPENCODE_CATALOG", "0")
        .current_dir(&cwd)
        .args([
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/chat", server.addr),
            "-model",
            "local",
            "-tools",
            "agent",
            "-no-suggest",
            "-json",
            "-p",
            "seed parent",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let raw = fs::read_to_string(&index_path).unwrap();
    let new_events: Vec<Value> = raw
        .lines()
        .skip(before_count)
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        new_events.iter().any(|e| e["event"] == "completed"),
        "{new_events:?}"
    );
    new_events[0]["parent_sid"].as_str().unwrap().to_owned()
}

#[test]
fn agents_commands_render_tables_overrides_and_custom_types_hint_in_real_host() {
    let root = TempRoot::new("tui-agents-panel");
    let cwd = root.project_canonical("cwd");
    let home = root.path.join("home");
    let paths = Paths::from_root(&home);

    let user_agents = paths.user_agents();
    fs::create_dir_all(&user_agents).unwrap();
    fs::write(
        user_agents.join("reviewer.md"),
        "---\ndescription: User reviewer\ntools: [read]\n---\nUser reviewer.\n",
    )
    .unwrap();
    let proj_agents = cwd.join(".arbitrate").join("agents");
    fs::create_dir_all(&proj_agents).unwrap();
    fs::write(
        proj_agents.join("reviewer.md"),
        "---\ndescription: Project reviewer\nprovider: glm\ntools: [read]\n---\nProject reviewer.\n",
    )
    .unwrap();

    let sid_1 = seed_session_with_subagent(&root, "bg task one", "child one work", true);
    let _sid_2 = seed_session_with_subagent(&root, "fg task two", "child two work", false);

    let server = MockHttp::start(vec![]);
    let out_session = host::command(
        &root,
        &server,
        &["-provider", "openai", "-resume", &sid_1, "-no-suggest"],
    )
    .env("OPENAI_API_KEY", "fixture")
    .env("TEST_TTY", "1")
    .env("TEST_INPUT", "@scrollback\n/agents\n/exit")
    .output()
    .unwrap();
    assert!(out_session.status.success(), "{out_session:?}");
    let screen_session = strip_ansi(&String::from_utf8(out_session.stdout).unwrap());
    for expected in [
        "SUB-SID",
        "TYPE",
        "MODE",
        "STATUS",
        "DESCRIPTION",
        "TOKENS",
        "bg task one",
        "1 custom agent type(s) defined — /agents types to list them",
    ] {
        assert!(
            screen_session.contains(expected),
            "missing {expected:?} in:\n{screen_session}"
        );
    }
    assert!(
        !screen_session.contains("fg task two"),
        "current session /agents should not include other session:\n{screen_session}"
    );

    let out_all_types = host::command(
        &root,
        &server,
        &["-provider", "openai", "-resume", &sid_1, "-no-suggest"],
    )
    .env("OPENAI_API_KEY", "fixture")
    .env("TEST_TTY", "1")
    .env(
        "TEST_INPUT",
        "@scrollback\n/agents --all\n/agents types\n/exit",
    )
    .output()
    .unwrap();
    assert!(out_all_types.status.success(), "{out_all_types:?}");
    let screen_all = strip_ansi(&String::from_utf8(out_all_types.stdout).unwrap());
    for expected in [
        "bg task one",
        "fg task two",
        "1 custom agent type(s) defined — /agents types to list them",
        "ORIGIN",
        "LANE",
        "reviewer",
        "reviewer overrides:",
    ] {
        assert!(
            screen_all.contains(expected),
            "missing {expected:?} in:\n{screen_all}"
        );
    }
    let unwrapped_all: String = screen_all.lines().collect();
    let user_override = std::path::Path::new("home")
        .join("agents")
        .join("reviewer.md");
    assert!(
        unwrapped_all.contains(user_override.to_str().unwrap()),
        "expected shadowed user path in:\n{screen_all}"
    );
    assert!(server.requests.lock().unwrap().is_empty());
}

#[test]
fn resumed_tui_prints_backfill_notice_to_stderr_and_renders_bg_done_badge_on_first_frame() {
    let root = TempRoot::new("tui-resume-bg-badge");
    let sid = seed_session_with_subagent(&root, "pending bg", "pending bg work", true);

    let server = MockHttp::start(vec![]);
    let out = host::command(
        &root,
        &server,
        &["-provider", "openai", "-resume", &sid, "-no-suggest"],
    )
    .env("OPENAI_API_KEY", "fixture")
    .env("TEST_TTY", "1")
    .env("TEST_INPUT", "@scrollback\n/exit")
    .output()
    .unwrap();
    assert!(out.status.success(), "{out:?}");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(
            "subagent: 1 background notice(s) from a prior session — delivered on your next message"
        ),
        "{stderr}"
    );
    let screen = strip_ansi(&String::from_utf8(out.stdout).unwrap());
    assert!(screen.contains("bg done 1"), "{screen}");
    assert!(server.requests.lock().unwrap().is_empty());
}

#[test]
fn no_save_interactive_host_supports_agents_types_and_preserves_all_three_trees() {
    for populated in [false, true] {
        let root = TempRoot::new("tui-nosave-agents");
        let cwd = root.project_canonical("cwd");
        let home = root.path.join("home");
        let sessions = root.path.join("sessions");
        let proj_dot = cwd.join(".arbitrate");

        if populated {
            seed_session_with_subagent(&root, "existing bg", "existing bg work", true);
            let proj_agents = proj_dot.join("agents");
            fs::create_dir_all(&proj_agents).unwrap();
            fs::write(
                proj_agents.join("custom-reviewer.md"),
                "---\ndescription: Custom reviewer\nprovider: glm\ntools: [read]\n---\nReview\n",
            )
            .unwrap();
        }

        let dirs = [&home, &sessions, &proj_dot];
        let snap = || dirs.map(|d| snapshot_tree(d));
        let before = snap();
        assert_eq!(
            before.iter().map(Option::is_some).collect::<Vec<_>>(),
            vec![populated; 3]
        );

        let server = MockHttp::start(vec![]);
        let out = host::command(
            &root,
            &server,
            &["-no-save", "-no-suggest", "-provider", "openai"],
        )
        .env("OPENAI_API_KEY", "fixture")
        .env("TEST_TTY", "1")
        .env("TEST_INPUT", "@scrollback\n/agents types\n/agents\n/exit")
        .output()
        .unwrap();
        assert!(out.status.success(), "populated={populated}: {out:?}");

        let screen = strip_ansi(&String::from_utf8(out.stdout).unwrap());
        for expected in [
            "TYPE",
            "ORIGIN",
            "LANE",
            "explore",
            "plan",
            "general-purpose",
        ] {
            assert!(
                screen.contains(expected),
                "populated={populated} missing {expected:?}:\n{screen}"
            );
        }
        if populated {
            assert!(screen.contains("custom-reviewer"), "{screen}");
        }
        let displayed: String = screen.lines().collect();
        assert!(
            displayed.contains("/agents: unavailable (--no-save or session not initialised)"),
            "{screen}"
        );
        assert!(server.requests.lock().unwrap().is_empty());
        assert_eq!(snap(), before, "populated={populated} wrote to disk");
    }
}

#[test]
fn interactive_session_notifies_only_subscribed_webhooks_after_a_long_turn() {
    let root = TempRoot::new("inline-session-notify");
    let mut slow = reply();
    if let Reply::Sse { chunks, delay_ms } = &mut slow {
        chunks.insert(0, ": waiting\n\n".into());
        *delay_ms = 1100;
    }
    let mut short = reply();
    if let Reply::Sse { chunks, delay_ms } = &mut short {
        chunks.insert(0, ": waiting\n\n".into());
        *delay_ms = 150;
    }
    let server = MockHttp::start(vec![slow, short]);
    let webhook = MockHttp::start(vec![Reply::Json {
        status: 200,
        body: "{}".into(),
    }]);
    let home = root.path.join("home");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("config.json"),
        json!({
            "session_notify_seconds": 1,
            "push_webhooks": [
                {"url": format!("http://{}/finished", webhook.addr), "events": ["session.completed"]},
                {"url": format!("http://{}/cron", webhook.addr), "events": ["cron.completed"]}
            ]
        })
        .to_string(),
    )
    .unwrap();

    let cron = Paths::from_root(home.clone());
    fs::create_dir_all(cron.cron_dir()).unwrap();
    fs::write(
        cron.cron_jobs(),
        r#"{"schema_version":1,"name":"fixture","schedule":"@every 1m","prompt":"scheduled","last_status":"scheduled"}"#,
    )
    .unwrap();

    // A short model name and /effort off leave room for the low-priority
    // cron badge even with "peak (off-peak in 12h59m)" on the 80-column backend.
    let output = host::command(
        &root,
        &server,
        &["--no-cron-tick", "-provider", "openai", "-model", "m"],
    )
    .env("OPENAI_API_KEY", "fixture")
    .env("TEST_TTY", "1")
    .env(
        "TEST_INPUT",
        "@scrollback\n/effort off\nlong fixture task\nshort fixture task\n/exit",
    )
    .output()
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    let screen = String::from_utf8_lossy(&output.stdout);
    assert!(screen.contains("cron 1"), "{screen}");
    assert!(!cron.cron_dir().join("jobs.jsonl.lock").exists());

    assert_eq!(server.requests.lock().unwrap().len(), 2, "{output:?}");
    let requests = webhook.requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "{output:?}");
    assert_eq!(requests[0].path, "/finished");
    let payload: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(payload["event"], "session.completed");
    assert_eq!(payload["body"], "Task: long fixture task");
}
