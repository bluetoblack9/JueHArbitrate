#[path = "support/host.rs"]
mod host;
mod support;

use arbitrate_state::session::{Session, Store};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use support::{
    TempRoot,
    mock_http::{MockHttp, Reply},
    snapshot_tree,
};

// A newly linked executable may spend tens of seconds in the OS loader.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(15);
struct Rpc {
    child: Child,
    lines: Receiver<String>,
    id: u32,
}
impl Drop for Rpc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Rpc {
    fn base_command(root: &TempRoot) -> std::process::Command {
        let mut command = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
        command
            .env("SEEK_HOME", root.path.join("home"))
            .env("SEEK_OPENCODE_CATALOG", "0")
            .env("SEEK_SESSIONS_DIR", root.path.join("store"))
            .env("SEEK_ACP_PROVIDER", "invalid")
            .env("SEEK_ACP_MODEL", "wrong")
            .env("SEEK_ACP_YOLO", "yes")
            .env("SEEK_ACP_LOG", root.path.join("trace"))
            .current_dir(root.project("cwd"))
            .arg("-rpc")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn command(root: &TempRoot, server: &MockHttp, extra: &[&str]) -> std::process::Command {
        let mut command = Self::base_command(root);
        command
            .args([
                "-provider",
                "compatible",
                "-base-url",
                &format!("http://{}/chat", server.addr),
            ])
            .args(extra);
        command
    }

    fn start(root: &TempRoot, server: &MockHttp, extra: &[&str]) -> Self {
        Self::spawn(Self::command(root, server, extra))
    }

    fn spawn(mut command: std::process::Command) -> Self {
        let mut child = command.spawn().unwrap();
        let output = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines,
            id: 0,
        }
    }

    fn call(&mut self, method: &str, params: Value) -> (Vec<Value>, Value) {
        self.id += 1;
        let req = json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params});
        writeln!(self.child.stdin.as_mut().unwrap(), "{req}").unwrap();
        let deadline = Instant::now()
            + if self.id == 1 {
                STARTUP_TIMEOUT
            } else {
                TIMEOUT
            };
        let mut events = vec![];
        loop {
            let line = self
                .lines
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| panic!("{method}: {e}, {:?}", self.child.try_wait()));
            let msg: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("{line}"));
            assert_eq!(msg["jsonrpc"], "2.0");
            if msg.get("id").is_some() {
                assert_eq!(msg["id"], self.id, "{msg}");
                assert_ne!(msg.get("result").is_some(), msg.get("error").is_some());
                return (events, msg);
            }
            assert_eq!(msg["method"], "agent/event");
            events.push(msg["params"].clone());
        }
    }
    fn query(&mut self, method: &str) -> Value {
        let (events, msg) = self.call(method, Value::Null);
        assert!(
            events.is_empty() && msg.get("result").is_some(),
            "{events:?} {msg}"
        );
        msg["result"].clone()
    }
    fn prompt(&mut self, text: &str) -> (Vec<Value>, Value) {
        self.call("agent/prompt", json!({"text":text}))
    }
    fn finish(mut self, success: bool) -> String {
        drop(self.child.stdin.take());
        self.wait(success)
    }

    fn wait(mut self, success: bool) -> String {
        let deadline = Instant::now()
            + if self.id == 0 {
                STARTUP_TIMEOUT
            } else {
                TIMEOUT
            };
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "RPC shutdown timed out");
            thread::sleep(Duration::from_millis(10));
        };
        let mut err = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .unwrap();
        assert_eq!(status.success(), success, "{err}");
        assert!(self.lines.recv_timeout(TIMEOUT).is_err());
        if success {
            assert_eq!(
                err.matches("arbitrate rpc: listening on stdin (JSON-RPC 2.0)")
                    .count(),
                1,
                "{err}"
            );
        }
        err
    }
}

#[cfg(unix)]
#[tokio::test]
async fn stdin_read_failure_cancels_an_inflight_prompt_and_discards_queued_input() {
    use std::os::{fd::OwnedFd, unix::net::UnixStream};

    let root = TempRoot::new("rpc-input-error");
    let (sent, streaming) = mpsc::channel();
    let (disconnected, closed) = mpsc::channel();
    let server = MockHttp::start(vec![Reply::SseUntilDisconnect {
        chunks: vec!["data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n".into()],
        body_sent: Some(sent),
        disconnected,
    }]);
    let (input, mut client) = UnixStream::pair().unwrap();
    let command = Rpc::command(&root, &server, &["-model", "local"]);
    let child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .stdin(Stdio::from(OwnedFd::from(input.try_clone().unwrap())))
        .spawn()
        .unwrap();
    client.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"agent/prompt\",\"params\":{\"text\":\"hello\"}}\n").unwrap();
    streaming.recv_timeout(STARTUP_TIMEOUT).unwrap();
    // The duplicate shares file status flags with the child's stdin. Wake
    // its pending read, then the next read returns WouldBlock instead of EOF.
    input.set_nonblocking(true).unwrap();
    client
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"agent/info\"}\n")
        .unwrap();
    let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(err.contains("rpc stdin:"), "{err}");
    closed
        .recv_timeout(TIMEOUT)
        .expect("provider was not cancelled");
    for line in String::from_utf8(out.stdout).unwrap().lines() {
        let frame: Value = serde_json::from_str(line).unwrap();
        assert_eq!(frame["method"], "agent/event", "{frame}");
    }
    assert!(store(&root).list().unwrap().0.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn interrupt_while_stdout_is_backpressured_exits_without_a_reader() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let root = TempRoot::new("rpc-backpressure");
    let server = MockHttp::start(vec![]);
    let command = Rpc::command(&root, &server, &["-model", "local", "-no-save"]);
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    // The method name is echoed in the error. Read only the first byte of
    // a response larger than the OS pipe, then keep both ends open.
    let request = json!({"jsonrpc":"2.0","id":1,"method":"x".repeat(2 * 1024 * 1024)});
    tokio::time::timeout(STARTUP_TIMEOUT, async {
        input
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        assert_eq!(output.read_u8().await.unwrap(), b'{');
    })
    .await
    .expect("RPC process did not start writing its response");
    tokio::time::timeout(TIMEOUT, async {
        assert!(
            std::process::Command::new("kill")
                .args(["-INT", &child.id().unwrap().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let status = child.wait().await.unwrap();
        assert_eq!(status.code(), Some(1));
        let mut err = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut err)
            .await
            .unwrap();
        assert!(err.contains("RPC connection cancelled"), "{err}");
    })
    .await
    .expect("RPC process did not stop while its stdout pipe was full");
}

#[test]
fn unrepresentable_list_time_is_an_rpc_error_and_does_not_end_the_connection() {
    let root = TempRoot::new("rpc-invalid-time");
    let server = MockHttp::start(vec![]);
    let mut saved = Session::new("local", "", "", false, false).unwrap();
    saved.updated_at = 253_402_300_800; // The first second of year 10000.
    drop(store(&root).create(saved).unwrap());
    let mut rpc = Rpc::start(&root, &server, &["-model", "local", "-no-save"]);
    let (_, reply) = rpc.call("session/list", Value::Null);
    assert_eq!(reply["error"]["code"], -32603, "{reply}");
    assert_eq!(rpc.query("agent/info")["model"], "local");
    rpc.finish(true);
}

#[cfg(unix)]
#[test]
fn interrupt_while_stdin_is_open_releases_the_writer() {
    let root = TempRoot::new("rpc-interrupt");
    let server = MockHttp::start(vec![text("saved")]);
    let mut rpc = Rpc::start(&root, &server, &["-model", "local"]);
    let result = rpc.prompt("hello").1;
    let id = result["result"]["session_id"].as_str().unwrap();
    assert!(
        std::process::Command::new("kill")
            .args(["-INT", &rpc.child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let err = rpc.wait(false);
    assert!(err.contains("RPC connection cancelled"), "{err}");
    drop(store(&root).open_for_resume(id).unwrap());
}

#[test]
fn rpc_with_acp_argument_ignores_acp_defaults_without_provider_or_model_flags() {
    let root = TempRoot::new("rpc-acp-defaults");
    let mut command = Rpc::base_command(&root);
    command
        .env("DEEPSEEK_API_KEY", "fixture")
        .args(["-no-save", "acp"]);
    let mut rpc = Rpc::spawn(command);
    assert_eq!(
        rpc.query("agent/info"),
        json!({
            "version":"0.9.0","model":"deepseek-flash","yolo":false
        })
    );
    rpc.finish(true);
    assert!(!root.path.join("trace").exists());
}

#[test]
fn rpc_with_acp_argument_respects_ordinary_startup_tick_gate() {
    for enabled in [true, false] {
        let root = TempRoot::new("rpc-tick");
        let lock = root.path.join("home/cron/tick.lock");
        let server = MockHttp::start(vec![text("done")]);
        let mut args = vec!["-model", "local"];
        if !enabled {
            args.push("-no-cron-tick");
        }
        args.push("acp");
        let mut rpc = Rpc::start(&root, &server, &args);
        assert_eq!(rpc.query("agent/info")["yolo"], false);
        let deadline = Instant::now() + TIMEOUT;
        while enabled && !lock.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(lock.exists(), enabled);
        assert_eq!(rpc.prompt("hello").1["result"]["turns"], 1);
        rpc.finish(true);
        assert!(!root.path.join("trace").exists());
        if enabled {
            assert!(
                arbitrate_tools::routines::flock::FileLock::try_lock(&lock)
                    .unwrap()
                    .is_some()
            );
        }
    }
}

fn reply(delta: Value, finish: &str) -> Reply {
    Reply::Sse {
        chunks: vec![
            format!(
                "data: {}\n\n",
                json!({"choices":[{"delta":delta,"finish_reason":finish}],"usage":{"prompt_tokens":5,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":1}}})
            ),
            "data: [DONE]\n\n".into(),
        ],
        delay_ms: 0,
    }
}
fn text(s: &str) -> Reply {
    reply(json!({"content":s}), "stop")
}
fn store(root: &TempRoot) -> Store {
    Store::at(root.path.join("store")).unwrap()
}
fn kinds(events: &[Value]) -> Vec<&str> {
    events.iter().map(|e| e["type"].as_str().unwrap()).collect()
}

#[test]
fn rpc_priority_and_queries_never_publish_empty_sessions() {
    let root = TempRoot::new("rpc-priority");
    let server = MockHttp::start(vec![]);
    for args in [
        &["-model", "local"][..],
        &["-model", "local", "acp"],
        &["-model", "local", "goal"],
        &["-model", "local", "-p", "unused", "-json"],
    ] {
        let mut rpc = Rpc::start(&root, &server, args);
        let info = rpc.query("agent/info");
        assert_eq!(info["model"], "local");
        assert_eq!(info["yolo"], false);
        assert!(info["session_id"].is_string());
        assert_eq!(rpc.query("session/list"), json!({"sessions":[]}));
        assert_eq!(rpc.prompt("").1["error"]["code"], -32602);
        rpc.finish(true);
        assert!(store(&root).list().unwrap().0.is_empty());
    }
    assert!(!root.path.join("trace").exists());
    assert!(server.requests.lock().unwrap().is_empty());
    let err = Rpc::start(&root, &server, &["autopilot"]).finish(false);
    assert!(err.contains("usage: arbitrate autopilot"), "{err}");
}

#[tokio::test]
async fn first_publish_latest_request_projection_and_resume() {
    let root = TempRoot::new("rpc-ledger");
    let server = MockHttp::start(vec![
        text("first answer"),
        text("second answer"),
        text("resumed"),
    ]);
    let store = store(&root);
    let old = Session::new("local", "", "", false, false).unwrap();
    drop(store.create(old.clone()).unwrap());
    let mut rpc = Rpc::start(&root, &server, &["-model", "deepseek-flash"]);
    let info = rpc.query("agent/info");
    let id = info["session_id"].as_str().unwrap();
    let list = rpc.query("session/list");
    assert_eq!(list["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(list["sessions"][0]["id"], old.id);
    for n in 1..=2 {
        let (events, msg) = rpc.prompt(&format!("question {n}"));
        assert_eq!(
            kinds(&events),
            ["turn_start", "text_delta", "turn_end"],
            "{msg}"
        );
        assert_eq!(events[2]["prompt_tokens"], 5);
        assert_eq!(
            msg["result"],
            json!({"session_id":id,"turns":1,"tool_calls":0,"prompt_tokens":5*n,"completion_tokens":2*n,"cache_hit_tokens":n})
        );
        let list = rpc.query("session/list");
        let row = list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap();
        assert_eq!(row["turns"], 1);
    }
    rpc.finish(true);
    let saved = store.load(id).unwrap().session;
    assert_eq!(saved.turns, 2);
    assert_eq!(saved.usage.total_tokens, 14);
    assert!(saved.cumulative_cost_usd > 0.);
    let before = snapshot_tree(store.dir());
    let mut registry = arbitrate_surfaces::rpc::Registry::new();
    arbitrate_surfaces::rpc::methods::register_all_with(
        &mut registry,
        arbitrate_core::paths::Paths::from_root(root.path.join("home")),
        store.clone(),
    );
    let request = json!({"jsonrpc":"2.0","id":7,"method":"stats/cache","params":{"sid":id}});
    let response =
        arbitrate_surfaces::rpc::dispatch_asset(&registry, request.to_string().as_bytes())
            .await
            .unwrap();
    let cache: Value = serde_json::from_str(response.result.unwrap().get()).unwrap();
    assert_eq!(cache["sid"], id);
    assert_eq!(cache["usage"]["total_tokens"], 14);
    assert!(cache["cost_usd"].as_f64().unwrap() > 0.);
    assert_eq!(snapshot_tree(store.dir()), before);
    let mut rpc = Rpc::start(&root, &server, &["-resume", id]);
    assert_eq!(rpc.query("agent/info")["session_id"], id);
    assert_eq!(rpc.prompt("next").1["result"]["prompt_tokens"], 15);
    rpc.finish(true);
    assert!(
        server.requests.lock().unwrap()[2]
            .body
            .contains("second answer")
    );
    assert!(store.load(id).unwrap().session.cumulative_cost_usd > saved.cumulative_cost_usd);
}

#[test]
fn length_does_not_publish_or_charge_and_keeps_context() {
    let root = TempRoot::new("rpc-length");
    let partial = reply(json!({"content":"cut short"}), "length");
    let server = MockHttp::start(vec![partial.clone(), text("complete"), partial]);
    let mut rpc = Rpc::start(&root, &server, &["-model", "local"]);
    let info = rpc.query("agent/info");
    let id = info["session_id"].as_str().unwrap();
    for n in 0..=1 {
        let (events, msg) = rpc.prompt("try");
        assert_eq!(kinds(&events), ["turn_start", "text_delta"]);
        assert_eq!(msg["error"]["code"], -32603);
        assert_eq!(rpc.query("agent/info"), info);
        let list = rpc.query("session/list");
        assert_eq!(list["sessions"].as_array().unwrap().len(), n);
        if n == 0 {
            assert_eq!(rpc.prompt("continue").1["result"]["prompt_tokens"], 5);
            assert!(
                server.requests.lock().unwrap()[1]
                    .body
                    .contains("cut short")
            );
        }
    }
    rpc.finish(true);
    let saved = store(&root).load(id).unwrap().session;
    assert_eq!(saved.turns, 1);
    assert_eq!(saved.usage.total_tokens, 7);
}

#[test]
fn no_save_lists_existing_but_ignores_resume_context() {
    let root = TempRoot::new("rpc-no-save");
    let server = MockHttp::start(vec![text("new"), text("fresh"), text("again")]);
    let cwd = root.project("cwd");
    let paths = [
        root.path.join("home"),
        root.path.join("store"),
        cwd.join(".arbitrate"),
    ];
    let snapshot = || paths.each_ref().map(|p| snapshot_tree(p));
    let before = snapshot();
    let mut rpc = Rpc::start(&root, &server, &["-no-save", "-model", "local"]);
    assert_eq!(rpc.query("session/list")["sessions"], json!([]));
    assert!(rpc.query("agent/info").get("session_id").is_none());
    let result = rpc.prompt("hi").1;
    assert!(result["result"].is_object() && result["result"].get("session_id").is_none());
    rpc.finish(true);
    assert_eq!(snapshot(), before);
    let mut saved = Session::new("inherited", "", "", true, false).unwrap();
    saved.usage.prompt_tokens = 100;
    saved.usage.total_tokens = 100;
    saved.effort = "low".into();
    saved.messages.push(arbitrate_core::types::Message {
        role: "user".into(),
        content: "OLD_SECRET".into(),
        ..Default::default()
    });
    let id = saved.id.clone();
    drop(store(&root).create_committed_at(saved, 100).unwrap());
    std::fs::create_dir_all(&paths[0]).unwrap();
    std::fs::create_dir_all(&paths[2]).unwrap();
    std::fs::write(
        arbitrate_core::paths::project_hooks_toml(&cwd),
        "[[session_start]]\nname='untrusted'\ncommand = 'echo touched > marker'\n",
    )
    .unwrap();
    for args in [
        &["-no-save", "-continue"][..],
        &["-no-save", "-resume", &id],
    ] {
        let before = snapshot();
        let mut rpc = Rpc::start(&root, &server, args);
        assert_eq!(
            rpc.query("agent/info"),
            json!({"version":"0.9.0","model":"inherited","yolo":true})
        );
        assert_eq!(rpc.query("session/list")["sessions"][0]["id"], id);
        let result = rpc.prompt("fresh").1;
        assert_eq!(result["result"]["prompt_tokens"], 5, "{result}");
        assert!(result["result"].get("session_id").is_none());
        rpc.finish(true);
        assert_eq!(snapshot(), before);
        assert!(!cwd.join("marker").exists());
    }
    assert!(
        server
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|req| !req.body.contains("OLD_SECRET"))
    );
}

#[test]
fn real_tool_events_report_utf8_bytes() {
    let root = TempRoot::new("rpc-tool");
    std::fs::write(root.project("cwd").join("fixture.txt"), "你好\n").unwrap();
    let server = MockHttp::start(vec![
        reply(
            json!({"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read","arguments":r#"{"path":"fixture.txt"}"#}}]}),
            "tool_calls",
        ),
        text("done"),
    ]);
    let mut rpc = Rpc::start(&root, &server, &["-model", "local", "-tools", "read"]);
    let (events, msg) = rpc.prompt("read");
    assert_eq!(
        kinds(&events),
        [
            "turn_start",
            "tool_start",
            "tool_end",
            "turn_end",
            "turn_start",
            "text_delta",
            "turn_end"
        ],
        "{events:?} {msg}"
    );
    let result = events[2]["result"].as_str().unwrap();
    assert!(result.contains("你好"));
    assert_eq!(events[2]["bytes"], result.len());
    assert_eq!(msg["result"]["turns"], 2);
    assert_eq!(msg["result"]["tool_calls"], 1);
    rpc.finish(true);
}

async fn tty_prompt(server: &MockHttp, args: &[&str]) -> (Vec<Value>, Value) {
    use tokio::io::AsyncWriteExt;
    let root = TempRoot::new("rpc-reasoning");
    // The compatible provider emits text only. Inject the loopback URL through
    // the same embedded DeepSeek host used by other CLI integration tests.
    let command = host::command(&root, server, args);
    let mut child = tokio::process::Command::from(command)
        .env("DEEPSEEK_API_KEY", "fixture")
        .env("TEST_TTY", "1")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let output = tokio::time::timeout(STARTUP_TIMEOUT, async {
        let mut input = child.stdin.take().unwrap();
        input
            .write_all(
                br#"{"jsonrpc":"2.0","id":42,"method":"agent/prompt","params":{"text":"hi"}}"#,
            )
            .await
            .unwrap();
        drop(input);
        child.wait_with_output().await.unwrap()
    })
    .await
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    // Ignore the outer test harness banner, which precedes the first frame.
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = stdout[stdout.find('{').unwrap()..]
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let events: Vec<_> = rows
        .iter()
        .filter_map(|row| row.get("params").cloned())
        .collect();
    let reply = rows.last().unwrap();
    assert_eq!(reply["id"], 42);
    (events, reply["result"].clone())
}

#[tokio::test]
async fn tty_host_passes_deepseek_reasoning_to_rpc_before_text() {
    let server = MockHttp::start(vec![reply(
        json!({"reasoning_content":"thinking","content":"done"}),
        "stop",
    )]);
    let (events, result) =
        tty_prompt(&server, &["-rpc", "-no-save", "-provider", "deepseek"]).await;
    assert_eq!(
        kinds(&events),
        ["turn_start", "reasoning_delta", "text_delta", "turn_end"],
        "{events:?}"
    );
    assert_eq!(events[1]["delta"], "thinking");
    assert_eq!(result["turns"], 1);
}

#[tokio::test]
async fn streaming_think_deltas_are_between_tool_start_and_end() {
    let server = MockHttp::start(vec![
        reply(
            json!({"tool_calls":[{"index":0,"id":"thought","type":"function","function":{"name":"think","arguments":r#"{"task":"Compare layouts"}"#}}]}),
            "tool_calls",
        ),
        reply(
            json!({"reasoning_content":"thinking","content":"summary"}),
            "stop",
        ),
        text("done"),
    ]);
    let (events, result) = tty_prompt(
        &server,
        &["-rpc", "-provider", "deepseek", "-tools", "think"],
    )
    .await;
    assert_eq!(
        kinds(&events),
        [
            "turn_start",
            "tool_start",
            "tool_delta",
            "tool_delta",
            "tool_end",
            "turn_end",
            "turn_start",
            "text_delta",
            "turn_end"
        ],
        "{events:?}"
    );
    assert_eq!(
        events[2],
        json!({"type":"tool_delta","id":"thought","name":"think","reasoning":true,"delta":"thinking"})
    );
    assert_eq!(
        events[3],
        json!({"type":"tool_delta","id":"thought","name":"think","delta":"summary"})
    );
    assert_eq!(result["turns"], 2);
    assert_eq!(result["tool_calls"], 1);
}
