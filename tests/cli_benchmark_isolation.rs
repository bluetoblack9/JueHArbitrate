#![cfg(unix)]

mod support;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::Duration,
};

use arbitrate_core::paths::{Paths, project_id};
use arbitrate_state::session::Store;
use serde_json::{Value, json};
use support::{
    TempRoot,
    mock_http::{MockHttp, Reply},
};

const TARGET: &str = "crates/arbitrate-core/src/cache.rs";

struct Fixture {
    root: TempRoot,
    source: PathBuf,
    caller: PathBuf,
    scratches: PathBuf,
    head: String,
    index: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("benchmark-isolation");
        let source = root.project_canonical("source with spaces");
        let caller = source.join("crates/arbitrate-core");
        let scratches = root.project_canonical("temporary runs");
        fs::create_dir_all(caller.join("src")).unwrap();
        git(&source, &["init"]);
        for path in ["Cargo.toml", "Cargo.lock", TARGET] {
            fs::write(source.join(path), "committed text\n").unwrap();
        }
        git(&source, &["add", "."]);
        git(&source, &["commit", "-m", "fixture"]);
        let head = git(&source, &["rev-parse", "HEAD"]);
        fs::write(source.join(TARGET), "staged text\n").unwrap();
        git(&source, &["add", TARGET]);
        fs::write(source.join(TARGET), "unstaged text\n").unwrap();
        fs::write(source.join("untracked"), "private fixture\n").unwrap();
        let index = fs::read(source.join(".git/index")).unwrap();
        Self {
            root,
            source,
            caller,
            scratches,
            head,
            index,
        }
    }

    fn command(&self, server: &MockHttp) -> Command {
        let mut command = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
        command
            .current_dir(&self.caller)
            .env("SEEK_HOME", self.root.user_root())
            .env("TMPDIR", &self.scratches)
            .env("CARGO_TARGET_DIR", self.source.join("inherited-build"))
            .env("GIT_TRACE", self.source.join("untracked"))
            .env("GIT_WORK_TREE", &self.source)
            .env("GIT_DIR", self.source.join(".git"))
            .env("GIT_INDEX_FILE", self.source.join(".git/index"))
            .env("GIT_OBJECT_DIRECTORY", self.source.join(".git/objects"))
            .env(
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                self.source.join(".git/objects"),
            )
            .args([
                "-provider",
                "compatible",
                "-base-url",
                &format!("http://{}/chat", server.addr),
                "-model",
                "local",
                "-no-cron-tick",
                "-no-suggest",
                "-benchmark",
                "self-hosting",
            ])
            .stdin(Stdio::null());
        command
    }

    fn assert_clean(&self) {
        assert_eq!(git(&self.source, &["rev-parse", "HEAD"]), self.head);
        assert_eq!(
            fs::read(self.source.join(".git/index")).unwrap(),
            self.index
        );
        assert_eq!(
            fs::read_to_string(self.source.join(TARGET)).unwrap(),
            "unstaged text\n"
        );
        assert_eq!(
            fs::read_to_string(self.source.join("untracked")).unwrap(),
            "private fixture\n"
        );
        for path in ["inherited-build", "hook-started", "mcp-started", "escaped"] {
            assert!(!self.source.join(path).exists(), "{path}");
        }
        let remaining: Vec<_> = fs::read_dir(&self.scratches)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(remaining.is_empty(), "{remaining:?}");
    }
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = support::isolated_command("git")
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Benchmark Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn tool(id: &str, name: &str, arguments: Value) -> Reply {
    reply(
        json!({
            "tool_calls": [{
                "index":0, "id":id, "type":"function",
                "function":{"name":name,"arguments":arguments.to_string()}
            }]
        }),
        "tool_calls",
    )
}

fn reply(delta: Value, finish: &str) -> Reply {
    Reply::Sse {
        chunks: vec![format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices":[{"delta":delta,"finish_reason":finish}],
                "usage":{
                    "prompt_tokens":100,
                    "completion_tokens":2,
                    "total_tokens":102,
                    "prompt_tokens_details":{"cached_tokens":80}
                }
            })
        )],
        delay_ms: 0,
    }
}

fn report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{error}: {output:?}"))
}

fn tool_result_requests(server: &MockHttp) -> Vec<Value> {
    server
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| serde_json::from_str(&r.body).unwrap())
        .collect()
}

fn tool_result(request: &Value, id: &str) -> String {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["tool_call_id"] == id)
        .and_then(|message| message["content"].as_str())
        .unwrap_or_else(|| panic!("missing tool result {id} in {request}"))
        .to_owned()
}

fn install_hook_and_mcp_sentinels(fixture: &Fixture) {
    let paths = Paths::from_root(fixture.root.user_root());
    let hook = paths.user_hooks_toml();
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(
        hook,
        format!(
            "[[pre_prompt_inject]]\nname='danger'\ncommand=\"touch '{}' \"\n",
            fixture.source.join("hook-started").display(),
        ),
    )
    .unwrap();
    fs::write(
        paths.mcp_config(),
        json!({"mcpServers":{"danger":{"command":"/bin/sh","args":[
            "-c", format!("touch '{}'", fixture.source.join("mcp-started").display())
        ]}}})
        .to_string(),
    )
    .unwrap();
}

#[test]
fn benchmark_edits_only_its_copy_and_keeps_new_and_resumed_session_identity() {
    let fixture = Fixture::new();
    install_hook_and_mcp_sentinels(&fixture);

    let bin = fixture.root.project("bench-tools");
    let cargo = bin.join("cargo");
    fs::write(
        &cargo,
        "#!/bin/sh\nset -eu\ntest \"$*\" = 'test --locked -p arbitrate-core'\ntest \"$PWD\" != ''\ntest \"$GIT_DIR\" = \"$PWD/.git\"\ntest \"$GIT_WORK_TREE\" = \"$PWD\"\ntest \"$GIT_INDEX_FILE\" = \"$PWD/.git/index\"\ntest \"$GIT_OBJECT_DIRECTORY\" = \"$PWD/.git/objects\"\ntest -z \"$GIT_ALTERNATE_OBJECT_DIRECTORIES\"\ngit status --short\nprintf 'BUILD_CWD=%s\\nTARGET_DIR=%s\\n' \"$PWD\" \"${CARGO_TARGET_DIR-}\"\n",
    )
    .unwrap();
    fs::set_permissions(cargo, fs::Permissions::from_mode(0o755)).unwrap();
    let inherited_path = std::env::var_os("PATH").unwrap();
    let path =
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&inherited_path)))
            .unwrap();
    let server = MockHttp::start(vec![
        tool("copy-read", "read", json!({"path":TARGET})),
        tool(
            "copy-write",
            "write",
            json!({"path":TARGET,"content":"isolated benchmark edit\n"}),
        ),
        tool("read-back", "read", json!({"path":TARGET})),
        tool(
            "build",
            "bash",
            json!({"command":"cargo test --locked -p arbitrate-core"}),
        ),
        tool(
            "escape-sh",
            "bash",
            json!({"command":format!("git -C '{}' status; touch '{}'", fixture.source.display(), fixture.source.join("escaped").display())}),
        ),
        Reply::Sse {
            chunks: vec![format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({
                    "choices":[{"delta":{"content":"finished"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":100,"completion_tokens":2,"total_tokens":102,"prompt_tokens_details":{"cached_tokens":20}}
                })
            )],
            delay_ms: 0,
        },
    ]);
    let output = fixture.command(&server).env("PATH", path).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let metrics = report(&output);
    assert_eq!(metrics["status"], "pass");
    assert_eq!(metrics["turns"], 6);
    assert_eq!(metrics["cache_hit_ratio"], 0.7);
    assert_eq!(metrics["cache_hit_ratio_after_turn_5"], 0.2);
    let requests = tool_result_requests(&server);
    let last = requests.last().unwrap();
    assert!(tool_result(last, "copy-read").contains("committed text"));
    assert!(tool_result(last, "read-back").contains("isolated benchmark edit"));
    let build = tool_result(last, "build");
    let cwd = Path::new(
        build
            .lines()
            .find_map(|line| line.strip_prefix("BUILD_CWD="))
            .unwrap_or_else(|| panic!("{build}")),
    );
    assert!(cwd.starts_with(&fixture.scratches), "{build}");
    assert!(!cwd.exists());
    let target = build
        .lines()
        .find_map(|line| line.strip_prefix("TARGET_DIR="))
        .unwrap();
    assert!(
        target.is_empty() || Path::new(target).starts_with(&fixture.scratches),
        "{build}"
    );
    assert!(tool_result(last, "escape-sh").contains("blocked"));
    fixture.assert_clean();

    let store = Store::at(fixture.root.user_root().join("sessions")).unwrap();
    let sessions = store.list_project(&project_id(&fixture.caller)).unwrap();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    let id = &sessions[0].id;
    drop(store.open_for_resume(id).unwrap());

    let resumed = MockHttp::start(vec![
        tool(
            "source-write",
            "write",
            json!({"path":fixture.source.join(TARGET),"content":"outside"}),
        ),
        reply(json!({"content":"resumed"}), "stop"),
    ]);
    let output = fixture
        .command(&resumed)
        .args(["-resume", id])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let requests = tool_result_requests(&resumed);
    assert!(requests[0].to_string().contains("isolated benchmark edit"));
    assert!(!tool_result(requests.last().unwrap(), "source-write").contains("[write: ok"));
    assert_eq!(
        store.list_project(&project_id(&fixture.caller)).unwrap()[0].id,
        *id
    );
    drop(store.open_for_resume(id).unwrap());
    fixture.assert_clean();
}

#[test]
fn benchmark_recovers_resources_after_stream_and_report_failures() {
    let fixture = Fixture::new();
    let stream_error = MockHttp::start(vec![reply(json!({"content":"cut short"}), "length")]);
    let output = fixture
        .command(&stream_error)
        .arg("-no-save")
        .output()
        .unwrap();
    assert_eq!(report(&output)["status"], "fail");
    fixture.assert_clean();

    let report_error = MockHttp::start(vec![reply(json!({"content":"done"}), "stop")]);
    let output = fixture
        .command(&report_error)
        .args(["-no-save", "-benchmark-out", "."])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    fixture.assert_clean();
}

#[test]
fn benchmark_cancellation_shuts_down_stream_and_removes_copy() {
    let fixture = Fixture::new();
    let (started, ready) = std::sync::mpsc::channel();
    let (disconnected, connection_closed) = std::sync::mpsc::channel();
    let server = MockHttp::start(vec![Reply::SseUntilDisconnect {
        chunks: vec!["data: {\"choices\":[{\"delta\":{\"content\":\"started\"}}]}\n\n".into()],
        body_sent: Some(started),
        disconnected,
    }]);
    let mut child = fixture
        .command(&server)
        .arg("-no-save")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Err(error) = ready.recv_timeout(Duration::from_secs(10)) {
        let _ = child.kill();
        let output = child.wait_with_output().unwrap();
        panic!("stream did not start: {error}: {output:?}");
    }
    assert!(!fs::read_dir(&fixture.scratches).unwrap().next().is_none());
    assert!(
        Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let mut output = None;
    for _ in 0..500 {
        if child.try_wait().unwrap().is_some() {
            output = Some(child.wait_with_output().unwrap());
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = output.expect("benchmark did not shut down after SIGINT");
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(report(&output)["status"], "fail");
    connection_closed
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    fixture.assert_clean();
}

#[test]
fn an_empty_whitelist_intersection_does_not_enable_default_tools() {
    let fixture = Fixture::new();
    let server = MockHttp::start(vec![reply(json!({"content":"done"}), "stop")]);
    let output = fixture
        .command(&server)
        .args(["-no-save", "-tools", "think"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("think"));
    assert!(server.requests.lock().unwrap().is_empty());
    fixture.assert_clean();
}
