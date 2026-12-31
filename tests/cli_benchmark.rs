#[path = "support/host.rs"]
mod host;
mod support;

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use arbitrate_state::session::Store;
use serde_json::{Value, json};
use support::{
    TempRoot, isolated_command,
    mock_http::{MockHttp, Reply},
};

const CACHE: &str = "crates/arbitrate-core/src/cache.rs";
const TYPES: &str = "crates/arbitrate-core/src/types.rs";

fn git(cwd: &Path, args: &[&str]) {
    let out = isolated_command("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("nonexistent-global-config"))
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn fixture() -> TempRoot {
    let root = TempRoot::new("benchmark");
    let cwd = root.project("cwd");
    fs::create_dir_all(cwd.join("crates/arbitrate-core/src")).unwrap();
    fs::write(
        cwd.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"crates/arbitrate-core\"]\n",
    )
    .unwrap();
    fs::write(
        cwd.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"arbitrate-core\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        cwd.join("crates/arbitrate-core/Cargo.toml"),
        "[package]\nname = \"arbitrate-core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        cwd.join("crates/arbitrate-core/src/lib.rs"),
        "pub mod cache;\npub mod types;\n",
    )
    .unwrap();
    fs::write(cwd.join(CACHE), "pub struct Tracker;\n").unwrap();
    fs::write(
        cwd.join(TYPES),
        "pub struct Usage;\nimpl Usage { pub fn hit_ratio(&self) -> f64 { 0.6 } }\n",
    )
    .unwrap();
    git(&cwd, &["init", "--quiet"]);
    git(&cwd, &["add", "."]);
    git(
        &cwd,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "-m",
            "fixture",
        ],
    );
    root
}

fn compatible(root: &TempRoot, server: &MockHttp, task: &str) -> Command {
    let mut cmd = isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
    cmd.current_dir(root.project("cwd"))
        .env("SEEK_HOME", root.path.join("home"))
        .env("SEEK_SESSIONS_DIR", root.path.join("sessions"))
        .env("SEEK_OPENCODE_CATALOG", "0")
        .args([
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/chat", server.addr),
            "-model",
            "local",
            "-no-cron-tick",
            "-benchmark",
            task,
        ]);
    cmd
}

fn sse(delta: Value, finish: &str, usage: Value) -> Reply {
    Reply::Sse {
        chunks: vec![
            format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":delta,"finish_reason":finish}],"usage":usage})
            ),
            "data: [DONE]\n\n".into(),
        ],
        delay_ms: 0,
    }
}

#[test]
fn no_save_resume_starts_fresh_and_validates_before_task_lookup() {
    let root = fixture();
    let server = MockHttp::start(vec![text("stop", 60)]);
    let mut prior =
        arbitrate_state::session::Session::new("model", "prior", "", true, false).unwrap();
    let id = prior.id.clone();
    prior.messages.push(arbitrate_core::types::Message {
        role: "user".into(),
        content: "prior history marker".into(),
        ..Default::default()
    });
    prior.usage.prompt_tokens = 250;
    prior.usage.total_tokens = 250;
    let directory = root.path.join("sessions");
    let store = Store::at(directory.clone()).unwrap();
    store.create_committed_at(prior, 1_800_000_000).unwrap();
    // Windows denies reads of a locked .lock file. Keep the writer active
    // during both CLI calls, but release it for each full directory snapshot.
    let before = support::snapshot_tree(&directory);
    let writer = store.open_for_resume(&id).unwrap().writer;
    let bad = compatible(&root, &server, "not-a-task")
        .args(["-resume", "absent"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("resume absent"),
        "{bad:?}"
    );
    let out = compatible(&root, &server, "self-hosting")
        .args(["-no-save", "-resume", &id])
        .output()
        .unwrap();
    assert_exit(&out, 0);
    assert_eq!(report(&out.stdout)["prompt_tokens"], 100);
    drop(writer);
    assert_eq!(support::snapshot_tree(&directory), before);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].body.contains("prior history marker"));
}

// The compatible lane normalizes usage to input + output via agent::translate.
// A deliberately inconsistent wire total checks that the report follows the ledger.
fn compatible_usage(hit: i64) -> Value {
    json!({"prompt_tokens":100,"completion_tokens":21,"total_tokens":135,"prompt_tokens_details":{"cached_tokens":hit}})
}

fn text(finish: &str, hit: i64) -> Reply {
    sse(
        json!({"content":"fixture reply"}),
        finish,
        compatible_usage(hit),
    )
}

fn report(stdout: &[u8]) -> Value {
    assert!(
        stdout.starts_with(b"{\n  "),
        "{}",
        String::from_utf8_lossy(stdout)
    );
    assert!(stdout.ends_with(b"\n}\n"));
    serde_json::from_slice(stdout).unwrap()
}

fn assert_exit(out: &Output, expected: i32) {
    assert_eq!(out.status.code(), Some(expected), "{out:?}");
}

#[test]
fn real_cli_reports_self_hosting_pass_and_cache_threshold_failure() {
    let root = fixture();
    for (hit, status, code) in [(60, "pass", 0), (59, "fail", 1)] {
        let server = MockHttp::start(vec![text("stop", hit)]);
        let out = compatible(&root, &server, "self-hosting")
            .arg("-no-save")
            .output()
            .unwrap();
        assert_exit(&out, code);
        let result = report(&out.stdout);
        assert_eq!(result["task"], "self-hosting");
        assert_eq!(result["status"], status);
        assert_eq!(result["turns"], 1);
        assert_eq!(result["cache_hit_ratio"], hit as f64 / 100.0);
        assert_eq!(result["cache_hit_ratio_after_turn_5"], 0.0);
        assert_eq!(result["total_tokens"], 121);
        assert_eq!(result["completion_tokens"], 21);
        assert_eq!(
            result["thresholds"],
            json!({"cache_hit_ratio_min":0.6,"fim_min_calls":0})
        );
        assert_eq!(result["thresholds_met"], hit == 60);
        assert!(result.get("errors").is_none());
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(stderr.contains("benchmark: self-hosting"), "{stderr}");
        assert!(stderr.contains(&format!("{hit}.0%")), "{stderr}");
        assert_eq!(stderr.contains("thresholds not met"), hit == 59);
        assert!(!stderr.contains("turn 6+"));
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let body: Value = serde_json::from_str(&requests[0].body).unwrap();
        let prompt = body["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(prompt.contains(CACHE), "{prompt}");
        assert!(
            prompt.contains("cargo test --locked -p arbitrate-core"),
            "{prompt}"
        );
        assert!(prompt.contains("self.cumulative().hit_ratio()"), "{prompt}");
    }
    assert!(!root.path.join("sessions").exists());
}

#[test]
fn real_cli_writes_report_to_file_even_when_fim_threshold_fails() {
    let root = fixture();
    let dest = root.project("cwd").join("report with spaces.json");
    fs::write(&dest, vec![b'x'; 4096]).unwrap();
    let server = MockHttp::start(vec![text("stop", 90)]);
    let out = compatible(&root, &server, "fim-patch")
        .args(["-no-save", "-benchmark-out", "report with spaces.json"])
        .output()
        .unwrap();
    assert_exit(&out, 1);
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("thresholds not met"),
        "{out:?}"
    );
    let result = report(&fs::read(dest).unwrap());
    assert_eq!(result["task"], "fim-patch");
    assert_eq!(result["status"], "fail");
    assert_eq!(result["cache_hit_ratio"], 0.9);
    assert_eq!(result["thresholds"]["fim_min_calls"], 1);
    assert_eq!(result["thresholds_met"], false);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].body.contains(TYPES), "{requests:?}");
    assert!(
        requests[0]
            .body
            .contains("cargo check --locked -p arbitrate-core"),
        "{requests:?}"
    );
}

#[test]
fn length_finish_reports_stream_error_and_commits_the_turn_once() {
    let root = fixture();
    let server = MockHttp::start(vec![text("length", 60)]);
    let out = compatible(&root, &server, "self-hosting").output().unwrap();
    assert_exit(&out, 0);
    let result = report(&out.stdout);
    assert_eq!(result["status"], "fail");
    assert_eq!(result["thresholds_met"], true);
    assert_eq!(result["turns"], 1);
    assert_eq!(result["prompt_tokens"], 100);
    assert_eq!(result["errors"].as_array().unwrap().len(), 1);
    let store = Store::at(root.path.join("sessions")).unwrap();
    let id = store.latest_id().unwrap().unwrap();
    let saved = store.load(&id).unwrap().session;
    assert_eq!(saved.turns, 1);
    assert_eq!(saved.usage.prompt_tokens, 100);
    assert_eq!(saved.usage.total_tokens, 121);
    assert!(!saved.yolo);
}

#[test]
fn inference_error_without_agent_end_is_reported() {
    let root = fixture();
    let server = MockHttp::start(vec![Reply::Json {
        status: 401,
        body: r#"{"error":{"message":"fixture rejected request"}}"#.into(),
    }]);
    let out = compatible(&root, &server, "self-hosting")
        .arg("-no-save")
        .output()
        .unwrap();
    assert_exit(&out, 1);
    let result = report(&out.stdout);
    assert_eq!(result["turns"], 0);
    assert_eq!(result["status"], "fail");
    assert_eq!(result["thresholds_met"], false);
    let errors = result["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(!result.to_string().contains("fixture rejected request"));
    assert!(
        errors[0].as_str().unwrap().contains("HTTP status 401"),
        "{errors:?}"
    );
}

#[test]
fn unknown_task_lists_choices_before_starting_and_creates_no_report() {
    let root = TempRoot::new("benchmark-unknown");
    let server = MockHttp::start(vec![]);
    let out = compatible(&root, &server, "invalid-preset")
        .args(["-benchmark-out", "missing.json"])
        .output()
        .unwrap();
    assert_exit(&out, 1);
    assert!(out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8(out.stderr).unwrap();
    for want in [
        "unknown benchmark task",
        "invalid-preset",
        "self-hosting",
        "fim-patch",
    ] {
        assert!(stderr.contains(want), "{stderr}");
    }
    assert!(server.requests.lock().unwrap().is_empty());
    assert!(!root.project("cwd").join("missing.json").exists());
    assert!(!root.path.join("sessions").exists());
}

#[test]
fn unwritable_output_does_not_fall_back_to_stdout() {
    let root = fixture();
    let server = MockHttp::start(vec![text("stop", 60)]);
    let out = compatible(&root, &server, "self-hosting")
        .args(["-no-save", "-benchmark-out", "."])
        .output()
        .unwrap();
    assert_exit(&out, 1);
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("benchmark report"),
        "{out:?}"
    );
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

fn deepseek_tool(id: &str, name: &str, args: Value) -> Reply {
    sse(
        json!({"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}),
        "tool_calls",
        deepseek_usage(),
    )
}

fn deepseek_usage() -> Value {
    json!({"prompt_tokens":100,"completion_tokens":10,"total_tokens":110,"prompt_cache_hit_tokens":80,"prompt_cache_miss_tokens":20})
}

#[test]
fn deepseek_fim_returns_an_edit_and_only_edit_changes_the_fixture() {
    let root = fixture();
    let old = "pub fn hit_ratio(&self) -> f64 { 0.6 } }";
    let before = "pub fn hit_ratio(&self) -> f64 { 0.6 }";
    let replacement =
        " pub fn summary(&self) -> &'static str { \"prompt=100 hit=80 miss=20 ratio=80.0%\" }";
    let server = MockHttp::start(vec![
        deepseek_tool("fim", "fim_complete", json!({"path":TYPES,"before_marker":before,"after_marker":" }\n"})),
        Reply::Json {
            status: 200,
            body: json!({"id":"fixture-fim","object":"text_completion","created":0,
                "model":"deepseek-flash","choices":[{"index":0,"text":replacement,"finish_reason":"stop"}],
                "usage":{"prompt_tokens":100,"completion_tokens":10,"total_tokens":110,"prompt_cache_hit_tokens":80,"prompt_cache_miss_tokens":20}}).to_string(),
        },
        deepseek_tool("peek", "read", json!({"path":TYPES})),
        deepseek_tool("patch", "edit", json!({"path":TYPES, "old_string":old, "new_string":format!("{before}{replacement} }}")})),
        deepseek_tool("verify", "read", json!({"path":TYPES})),
        sse(json!({"content":"complete"}), "stop", deepseek_usage()),
    ]);
    let output = root.path.join("fim.json");
    let cmd_args = [
        "-provider",
        "deepseek",
        "-no-cron-tick",
        "-benchmark",
        "fim-patch",
        "-benchmark-out",
        output.to_str().unwrap(),
        "-tools",
        "fim_complete,read,edit",
    ];
    let out = host::command(&root, &server, &cmd_args)
        .env("DEEPSEEK_API_KEY", "fixture-key")
        .output()
        .unwrap();
    assert_exit(&out, 0);
    let result = report(&fs::read(output).unwrap());
    assert_eq!(result["status"], "pass");
    assert_eq!(result["turns"], 5);
    assert_eq!(result["total_tool_calls"], 4);
    assert_eq!(result["fim_calls"], 1);
    assert_eq!(result["fim_usage_ratio"], 0.25);
    assert_eq!(result["cache_hit_ratio"], 0.8);
    assert_eq!(result["cache_hit_ratio_after_turn_5"], 0.0);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cache ratio (turn 6+)"),
        "{out:?}"
    );
    let requests = server.requests.lock().unwrap();
    let paths: Vec<_> = requests.iter().map(|req| req.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/chat/completions",
            "/beta/completions",
            "/chat/completions",
            "/chat/completions",
            "/chat/completions",
            "/chat/completions"
        ]
    );
    let fim: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert!(fim["prompt"].as_str().unwrap().ends_with(before));
    assert_eq!(fim["suffix"], " }\n");
    let tool_result = |index: usize| -> Value {
        let body: Value = serde_json::from_str(&requests[index].body).unwrap();
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rfind(|m| m["role"] == "tool")
            .unwrap()["content"]
            .clone()
    };
    assert!(
        tool_result(2)
            .as_str()
            .unwrap()
            .contains("Call edit with these arguments")
    );
    let before_edit = tool_result(3);
    assert!(before_edit.as_str().unwrap().contains(old), "{before_edit}");
    assert!(
        !before_edit.as_str().unwrap().contains("pub fn summary"),
        "{before_edit}"
    );
    assert!(
        tool_result(4).as_str().unwrap().contains("pub fn summary"),
        "{}",
        tool_result(4)
    );
    let after_edit = tool_result(5);
    assert!(
        after_edit.as_str().unwrap().contains("pub fn summary"),
        "{after_edit}"
    );
    assert!(
        !fs::read_to_string(root.project("cwd").join(TYPES))
            .unwrap()
            .contains("pub fn summary")
    );
    let store = Store::at(root.path.join("sessions")).unwrap();
    let saved = store
        .load(&store.latest_id().unwrap().unwrap())
        .unwrap()
        .session;
    assert_eq!(saved.turns, 5);
    assert_eq!(saved.tool_calls, 4);
    assert_eq!(saved.usage.prompt_tokens, 500);
}

#[test]
fn cancelled_http_stream_produces_failed_report_and_nonzero_exit() {
    let root = fixture();
    let marker = root.path.join("request-arrived");
    let signal_marker = marker.clone();
    let (disconnected, received) = std::sync::mpsc::channel();
    let server = MockHttp::start_with(move |_| {
        fs::write(&signal_marker, "").unwrap();
        Reply::SseUntilDisconnect {
            chunks: vec![],
            body_sent: None,
            disconnected: disconnected.clone(),
        }
    });
    let path = root.path.join("cancel.json");
    let out = host::command(
        &root,
        &server,
        &[
            "-provider",
            "deepseek",
            "-no-cron-tick",
            "-no-save",
            "-benchmark",
            "self-hosting",
            "-benchmark-out",
            path.to_str().unwrap(),
        ],
    )
    .env("DEEPSEEK_API_KEY", "fixture-key")
    .env("TEST_CANCEL_FILE", marker)
    .output()
    .unwrap();
    assert_exit(&out, 1);
    let result = report(&fs::read(path).unwrap());
    assert_eq!(result["status"], "fail");
    assert_eq!(result["turns"], 0);
    assert!(
        result["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|error| error.as_str().unwrap().contains("cancel"))
    );
    received
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
}
