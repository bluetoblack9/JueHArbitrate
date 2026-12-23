mod support;

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use arbitrate_state::session::Store;
use serde_json::{Value, json};
use support::{
    TempRoot,
    mock_http::{MockHttp, Reply},
};

struct Cli {
    _root: TempRoot,
    cwd: PathBuf,
    home: PathBuf,
    server: MockHttp,
}

impl Cli {
    fn new(replies: Vec<Reply>) -> Self {
        let root = TempRoot::new("ndjson");
        let cwd = root.project("cwd");
        let home = root.path.join("home");
        Self {
            _root: root,
            cwd,
            home,
            server: MockHttp::start(replies),
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
        command
            .env("SEEK_HOME", &self.home)
            .current_dir(&self.cwd)
            .args([
                "-provider",
                "compatible",
                "-base-url",
                &format!("http://{}/chat", self.server.addr),
                "-model",
                "local",
            ])
            .args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn request(&self, index: usize) -> Value {
        serde_json::from_str(&self.server.requests.lock().unwrap()[index].body).unwrap()
    }

    fn store(&self) -> Store {
        Store::at(self.home.join("sessions")).unwrap()
    }
}

fn chunk(delta: Value, finish: &str, usage: Value) -> String {
    format!(
        "data: {}\n\n",
        json!({"choices":[{"delta":delta,"finish_reason":finish}],"usage":usage})
    )
}

fn text(text: &str, finish: &str, usage: Value) -> Reply {
    Reply::Sse {
        chunks: vec![
            chunk(json!({"content":text}), finish, usage),
            "data: [DONE]\n\n".into(),
        ],
        delay_ms: 0,
    }
}

fn tool(id: &str, name: &str, args: &str, usage: Value) -> Reply {
    Reply::Sse {
        chunks: vec![
            chunk(
                json!({"tool_calls":[{"index":0,"id":id,"type":"function",
              "function":{"name":name,"arguments":args}}]}),
                "tool_calls",
                usage,
            ),
            "data: [DONE]\n\n".into(),
        ],
        delay_ms: 0,
    }
}

fn rows(output: &Output) -> Vec<Value> {
    assert!(output.stdout.ends_with(b"\n"), "{output:?}");
    std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn kinds(rows: &[Value]) -> Vec<&str> {
    rows.iter()
        .map(|row| row["type"].as_str().unwrap())
        .collect()
}

#[test]
fn plain_text_omits_zero_fields_and_escapes_control_characters() {
    let cli = Cli::new(vec![text(
        "a\nb\t\u{0001}中",
        "stop",
        json!({"prompt_tokens":5,"completion_tokens":2}),
    )]);
    let out = cli.run(&["-p", "hi", "-json", "--no-save"]);
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    assert_eq!(
        rows(&out),
        [
            json!({"type":"agent_start","model":"local"}),
            json!({"type":"turn_start"}),
            json!({"type":"text_delta","delta":"a\nb\t\u{0001}中"}),
            json!({"type":"turn_end","prompt_tokens":5,"completion_tokens":2}),
            json!({"type":"agent_end","turns":1,"prompt_tokens":5,"completion_tokens":2}),
        ]
    );
}

#[test]
fn failed_inference_emits_one_error_without_agent_end() {
    let cli = Cli::new(vec![Reply::Json {
        status: 401,
        body: r#"{"error":{"message":"denied"}}"#.into(),
    }]);
    let out = cli.run(&["-p", "hi", "-json"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!out.stderr.is_empty());
    let lines = rows(&out);
    assert_eq!(kinds(&lines), ["agent_start", "turn_start", "error"]);
    assert!(lines[2]["error"].is_string());
    assert_eq!(lines[2].as_object().unwrap().len(), 2);
}

#[test]
fn tool_results_and_errors_are_disjoint_and_usage_is_cumulative() {
    let path = r#"{"path":"fixture.txt"}"#;
    let cli = Cli::new(vec![
        tool(
            "good",
            "read",
            path,
            json!({"prompt_tokens":8,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":5}}),
        ),
        tool(
            "bad",
            "read",
            "{}",
            json!({"prompt_tokens":6,"completion_tokens":2}),
        ),
        text(
            "done",
            "stop",
            json!({"prompt_tokens":4,"completion_tokens":1}),
        ),
    ]);
    std::fs::write(cli.cwd.join("fixture.txt"), "你好\n").unwrap();
    let out = cli.run(&["-p", "inspect", "-json", "-tools", "read"]);
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    let lines = rows(&out);
    assert_eq!(
        kinds(&lines),
        [
            "agent_start",
            "turn_start",
            "tool_start",
            "tool_end",
            "turn_end",
            "turn_start",
            "tool_start",
            "tool_end",
            "turn_end",
            "turn_start",
            "text_delta",
            "turn_end",
            "agent_end",
        ]
    );
    assert_eq!(
        lines[2],
        json!({"type":"tool_start","id":"good","name":"read","args":path})
    );
    let result = lines[3]["result"].as_str().unwrap();
    assert!(result.contains("你好"));
    assert!(result.len() > result.chars().count());
    assert_eq!(
        lines[3],
        json!({"type":"tool_end","id":"good","name":"read","result":result,"bytes":result.len()})
    );
    assert_eq!(
        lines[4],
        json!({"type":"turn_end","prompt_tokens":8,"completion_tokens":3,"cache_hit_tokens":5,"tool_calls":1})
    );
    assert_eq!(lines[5], json!({"type":"turn_start","index":1}));
    assert_eq!(
        lines[6],
        json!({"type":"tool_start","id":"bad","name":"read","args":"{}"})
    );
    let error = lines[7]["error"].as_str().unwrap();
    assert!(error.contains("path"), "{error}");
    assert_eq!(
        lines[7],
        json!({"type":"tool_end","id":"bad","name":"read","error":error})
    );
    assert_eq!(
        lines[11],
        json!({"type":"turn_end","index":2,"prompt_tokens":4,"completion_tokens":1})
    );
    let id = lines[12]["session_id"].as_str().unwrap();
    assert_eq!(
        lines[12],
        json!({"type":"agent_end","turns":3,"tool_calls":2,"prompt_tokens":18,"completion_tokens":6,"cache_hit_tokens":5,"session_id":id})
    );
    let stored = cli.store().load(id).unwrap().session;
    assert_eq!(
        (stored.turns, stored.tool_calls, stored.usage.prompt_tokens),
        (3, 2, 18)
    );
}

#[test]
fn ordinary_permission_denial_is_a_tool_result() {
    let cli = Cli::new(vec![
        tool(
            "blocked",
            "write",
            r#"{"path":"../outside.txt","content":"should never be written"}"#,
            Value::Null,
        ),
        text("safe", "stop", Value::Null),
    ]);
    let out = cli.run(&["-p", "try", "-json", "-tools", "write", "--no-save"]);
    assert!(out.status.success(), "{out:?}");
    let lines = rows(&out);
    let denied = &lines[3];
    let result = denied["result"].as_str().unwrap();
    assert!(result.contains("denied"), "{result}");
    assert_eq!(
        denied,
        &json!({"type":"tool_end","id":"blocked","name":"write","result":result,"bytes":result.len()})
    );
    assert!(!cli.cwd.join("../outside.txt").exists());
    let messages = cli.request(1)["messages"].as_array().unwrap().clone();
    assert!(messages.iter().any(|message| message["role"] == "tool"
        && message["content"].as_str().unwrap().contains("denied")));
}

#[test]
fn plan_denies_writes_and_propose_cannot_approve_headlessly() {
    let cli = Cli::new(vec![
        tool(
            "write",
            "write",
            r#"{"path":"forbidden.txt","content":"proposal"}"#,
            Value::Null,
        ),
        tool(
            "proposal",
            "propose",
            r#"{"problem":"Change the file","steps":["Read before changing it"]}"#,
            Value::Null,
        ),
        text("Waiting for approval", "stop", Value::Null),
    ]);
    let out = cli.run(&[
        "-p",
        "plan a change",
        "-json",
        "-plan",
        "-tools",
        "propose,write",
    ]);
    assert!(out.status.success(), "{out:?}");
    let lines = rows(&out);
    assert_eq!(
        kinds(&lines),
        [
            "agent_start",
            "turn_start",
            "tool_start",
            "tool_end",
            "turn_end",
            "turn_start",
            "tool_start",
            "tool_end",
            "turn_end",
            "turn_start",
            "text_delta",
            "turn_end",
            "agent_end",
        ]
    );
    let denial = lines[3]["result"].as_str().unwrap();
    assert!(denial.contains("plan mode"), "{denial}");
    assert_eq!(
        lines[3],
        json!({"type":"tool_end","id":"write","name":"write","result":denial,"bytes":denial.len()})
    );
    let proposal = lines[7].as_object().unwrap();
    assert_eq!(proposal["name"], "propose");
    let response = proposal
        .get("result")
        .or_else(|| proposal.get("error"))
        .unwrap()
        .as_str()
        .unwrap();
    assert!(response.contains("approval"), "{response}");
    let id = lines[12]["session_id"].as_str().unwrap();
    assert!(cli.store().load(id).unwrap().session.plan);
    assert!(!cli.cwd.join("forbidden.txt").exists());
}

#[test]
fn truncated_inference_exits_with_one_error_after_the_partial_text() {
    let cli = Cli::new(vec![text(
        "partial",
        "length",
        json!({"completion_tokens":2}),
    )]);
    let out = cli.run(&["-json", "-p", "hi", "-max-tokens", "2", "--no-save"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let lines = rows(&out);
    assert_eq!(
        kinds(&lines),
        ["agent_start", "turn_start", "text_delta", "error"]
    );
    assert_eq!(lines[2], json!({"type":"text_delta","delta":"partial"}));
    let error = lines[3]["error"].as_str().unwrap();
    assert_eq!(lines[3], json!({"type":"error","error":error}));
    assert!(
        error.contains("response truncated (finish_reason=length, max_tokens=2)"),
        "{error}"
    );
    assert!(std::str::from_utf8(&out.stderr).unwrap().contains(error));
    assert_eq!(cli.server.requests.lock().unwrap().len(), 1);
}

#[test]
fn piped_prompt_uses_print_mode_and_keeps_progress_and_stats_on_stderr() {
    let file = format!("sample-{}.txt", "中".repeat(65));
    let args = json!({"path":file}).to_string();
    let cli = Cli::new(vec![
        tool(
            "read",
            "read",
            &args,
            json!({"prompt_tokens":4,"completion_tokens":1}),
        ),
        text(
            "Printed answer",
            "stop",
            json!({"prompt_tokens":7,"completion_tokens":2}),
        ),
    ]);
    std::fs::write(cli.cwd.join(file), "fixture\n").unwrap();
    let mut child = cli
        .command(&["-tools", "read"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"  Read the fixture\nsecond input line\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"Printed answer\n");
    let stderr = std::str::from_utf8(&out.stderr).unwrap();
    for expected in [
        "tier:",
        "[tool] → read",
        "[tool] ← read",
        "bytes)",
        "--- arbitrate stats ---",
        "yolo:         false",
        "plan:         false",
        "model:        local",
        "turns:        2",
        "tool calls:   1",
        "ttfb:",
        "elapsed:",
        "prompt tok:   11",
        "completion:   3 tok",
        "est. cost:",
        "session:",
        "--resume to continue",
    ] {
        assert!(stderr.contains(expected), "missing {expected:?}: {stderr}");
    }
    let expected = format!(
        "[tool] → read {{\"path\":\"sample-{}…\x1b[0m",
        "中".repeat(61)
    );
    assert!(stderr.contains(&expected), "{stderr}");
    let request = cli.request(0);
    let prompt = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(
        prompt.starts_with("  Read the fixture\nsecond input line\n"),
        "{prompt}"
    );
}

#[cfg(unix)]
#[test]
fn sigint_and_sigterm_cancel_active_stream_and_release_session_lock() {
    use std::{
        io::{BufRead, BufReader},
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    for signal in ["-INT", "-TERM"] {
        let (disconnected, closed) = mpsc::channel();
        let cli = Cli::new(vec![Reply::SseUntilDisconnect {
            chunks: vec![chunk(json!({"content":"partial"}), "", Value::Null)],
            body_sent: None,
            disconnected,
        }]);
        let mut child = cli
            .command(&["-p", "pause", "-json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, lines) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let wait = Duration::from_secs(10);
        let mut first = Vec::new();
        for _ in 0..3 {
            match lines.recv_timeout(wait) {
                Ok(line) => first.push(line),
                Err(error) => {
                    let _ = child.kill();
                    let output = child.wait_with_output().unwrap();
                    let requests = cli.server.requests.lock().unwrap().len();
                    panic!(
                        "{signal}: missing live JSON: {error}, received {first:?}, requests {requests}, {output:?}"
                    );
                }
            }
        }
        let before: Vec<Value> = first
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(kinds(&before), ["agent_start", "turn_start", "text_delta"]);
        assert_eq!(before[2]["delta"], "partial");

        let sent = Command::new("/bin/kill")
            .args([signal, &child.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        let deadline = Instant::now() + wait;
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let output = child.wait_with_output().unwrap();
                panic!("CLI did not exit after {signal}: {output:?}");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{signal}: {output:?}");
        closed
            .recv_timeout(wait)
            .expect("provider stream disconnected on cancellation");
        reader.join().unwrap();
        let remaining: Vec<Value> = lines
            .try_iter()
            .map(|line| serde_json::from_str(&line).unwrap())
            .collect();
        assert_eq!(kinds(&remaining), ["agent_end"]);
        let id = remaining[0]["session_id"].as_str().unwrap();
        assert_eq!(remaining[0], json!({"type":"agent_end","session_id":id}));
        let reopened = cli.store().open_for_resume(id);
        assert!(reopened.is_ok(), "{signal}: {:?}", reopened.err());
    }
}

#[test]
fn non_git_worktree_tool_remains_selectable_and_reports_failure_to_the_model() {
    let cli = Cli::new(vec![
        tool("create", "enter_worktree", "{}", Value::Null),
        text("handled", "stop", Value::Null),
    ]);
    let out = cli.run(&[
        "-p",
        "try",
        "-json",
        "-yolo",
        "-tools",
        "enter_worktree,exit_worktree",
    ]);
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    let lines = rows(&out);
    let result = lines.iter().find(|row| row["type"] == "tool_end").unwrap();
    assert!(
        result["result"]
            .as_str()
            .unwrap()
            .starts_with("[worktree: failed reason=create_error] "),
        "{result:?}"
    );
    let request = cli.request(0);
    let names: Vec<_> = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["enter_worktree", "exit_worktree"]);
}

#[test]
fn saved_startup_is_quiet_with_git_missing_from_path() {
    let cli = Cli::new(vec![text("ready", "stop", Value::Null)]);
    let empty_path = cli._root.project("empty-path");
    let out = cli
        .command(&["-p", "start", "-json"])
        .env("PATH", empty_path)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    assert_eq!(rows(&out).last().unwrap()["type"], "agent_end");
    let request = cli.request(0);
    let tools = request["tools"].as_array().unwrap();
    for name in ["enter_worktree", "exit_worktree"] {
        assert!(tools.iter().any(|tool| tool["function"]["name"] == name));
    }
}

#[test]
fn no_save_worktree_creation_and_cleanup_only_write_the_managed_worktree_state() {
    let mut cli = Cli::new(vec![
        tool(
            "create",
            "enter_worktree",
            r#"{"branch":"fixture-worktree"}"#,
            Value::Null,
        ),
        text("created", "stop", Value::Null),
    ]);
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let out = support::isolated_command("git")
            .current_dir(cwd)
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
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&cli.cwd, &["init", "-b", "main"]);
    git(&cli.cwd, &["commit", "--allow-empty", "-m", "initial"]);
    let base = git(&cli.cwd, &["rev-parse", "HEAD"]);
    let sessions = cli._root.path.join("session-override");
    let run = |cli: &Cli, tool_name| {
        let out = cli
            .command(&[
                "-p",
                "worktree",
                "-json",
                "-yolo",
                "--no-save",
                "-tools",
                tool_name,
            ])
            .env("SEEK_SESSIONS_DIR", &sessions)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        assert!(!sessions.exists());
        assert!(!cli.cwd.join(".arbitrate").exists());
        assert_eq!(
            std::fs::read_dir(&cli.home)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>(),
            ["projects"],
        );
        let project_dirs: Vec<_> = std::fs::read_dir(cli.home.join("projects"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(project_dirs.len(), 1);
        assert_eq!(
            std::fs::read_dir(&project_dirs[0])
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>(),
            ["worktrees"],
        );
        assert_eq!(git(&cli.cwd, &["branch", "--show-current"]), "main");
        assert_eq!(git(&cli.cwd, &["rev-parse", "HEAD"]), base);
        rows(&out)
            .into_iter()
            .find(|row| row["type"] == "tool_end")
            .unwrap()["result"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    let created = run(&cli, "enter_worktree");
    let path = created
        .strip_prefix("[worktree: created path=")
        .and_then(|result| result.strip_suffix(&format!(" branch=fixture-worktree base={base}]")))
        .unwrap_or_else(|| panic!("unexpected create result: {created}"));
    let path = PathBuf::from(path);
    assert!(path.exists());

    let dirty = path.join("changes.txt");
    std::fs::write(&dirty, "keep").unwrap();
    let args = json!({"path": path, "if_dirty": "keep"}).to_string();
    cli.server = MockHttp::start(vec![
        tool("keep", "exit_worktree", &args, Value::Null),
        text("kept", "stop", Value::Null),
    ]);
    assert_eq!(
        run(&cli, "exit_worktree"),
        format!(
            "[worktree: kept path={} branch=fixture-worktree changes=1]",
            path.display()
        )
    );
    assert_eq!(std::fs::read_to_string(&dirty).unwrap(), "keep");
    std::fs::remove_file(dirty).unwrap();

    cli.server = MockHttp::start(vec![
        tool("clean", "exit_worktree", &args, Value::Null),
        text("cleaned", "stop", Value::Null),
    ]);
    assert_eq!(run(&cli, "exit_worktree"), "[worktree: cleaned]");
    assert!(!path.exists());
}
