#[path = "support/host.rs"]
mod host;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use arbitrate_core::paths::Paths;
use serde_json::{Value, json};
use support::{
    TempRoot,
    mock_http::{MockHttp, Recorded, Reply},
};

fn sse(delta: Value, finish: &str) -> Reply {
    let event = json!({"choices":[{"delta":delta,"finish_reason":finish}],
        "usage":{"prompt_tokens":11,"completion_tokens":2,"total_tokens":13}});
    Reply::Sse {
        chunks: vec![format!("data: {event}\n\ndata: [DONE]\n\n")],
        delay_ms: 0,
    }
}
fn delegate(args: Value) -> Reply {
    tools(&[tool_call(0, "delegate1", "agent", args)])
}

fn tool_call(index: usize, id: &str, name: &str, args: Value) -> Value {
    json!({
        "index": index, "id": id, "type": "function",
        "function": {"name":name, "arguments":args.to_string()}
    })
}

fn tools(calls: &[Value]) -> Reply {
    sse(json!({"tool_calls":calls}), "tool_calls")
}

fn text(content: &str) -> Reply {
    sse(json!({"content":content}), "stop")
}

fn command(cwd: &Path, home: &Path, server: &MockHttp, tool_names: &str) -> Command {
    let mut command = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
    command
        .env("SEEK_HOME", home)
        .env("SEEK_OPENCODE_CATALOG", "0")
        .current_dir(cwd)
        .args([
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/chat", server.addr),
            "-model",
            "local",
            "-tools",
            tool_names,
            "-no-suggest",
            "-json",
            "-p",
            "parent private",
        ]);
    command
}

fn assert_ndjson(output: &Output) {
    assert!(output.status.success(), "{output:?}");
    let rows: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        rows.iter().any(|row| row["type"] == "agent_end"),
        "{rows:?}"
    );
}

fn events(paths: &Paths, cwd: &Path) -> Vec<Value> {
    fs::read_to_string(paths.subagents_index(cwd))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn header<'a>(request: &'a Recorded, name: &str) -> Option<&'a str> {
    request.headers.iter().find_map(|(key, value)| {
        key.eq_ignore_ascii_case(name)
            .then(|| std::str::from_utf8(value).unwrap())
    })
}

fn body(request: &Recorded) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

fn tool_names(request: &Value) -> Vec<&str> {
    request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect()
}

fn tool_result<'a>(request: &'a Value, id: &str) -> &'a str {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|message| {
            (message["role"] == "tool" && message["tool_call_id"] == id)
                .then(|| message["content"].as_str().unwrap())
        })
        .unwrap_or_else(|| panic!("missing {id} result in {request}"))
}

fn has_tool_result(request: &Value) -> bool {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|message| message["role"] == "tool")
}

#[test]
fn saved_parent_delegates_with_an_empty_child_registry_and_no_history() {
    let root = TempRoot::new("foreground");
    let cwd = root.project_canonical("repo");
    let home = root.path.join("home");
    let parent_sessions = root.path.join("parent-sessions");
    let server = MockHttp::start(vec![
        delegate(json!({"description":"audit","prompt":"child task"})),
        text("audit result"),
        text("parent done"),
    ]);
    let output = command(&cwd, &home, &server, "agent")
        .env("SEEK_SESSIONS_DIR", &parent_sessions)
        .output()
        .unwrap();
    assert_ndjson(&output);
    let reqs: Vec<Value> = server
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| serde_json::from_str(&r.body).unwrap())
        .collect();
    assert_eq!(reqs.len(), 3, "{reqs:?}");
    assert_eq!(reqs[0]["tools"][0]["function"]["name"], "agent");
    assert!(reqs[1]["tools"].as_array().is_none_or(Vec::is_empty));
    let child = reqs[1]["messages"].to_string();
    assert!(child.contains("child task") && !child.contains("parent private"));
    let last = reqs[2]["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["tool_call_id"], "delegate1");
    assert!(
        last["content"]
            .as_str()
            .unwrap()
            .starts_with("[agent: completed] audit result"),
        "{last}"
    );
    let paths = Paths::from_root(&home);
    let rows = fs::read_to_string(paths.subagents_index(&cwd)).unwrap();
    let events: Vec<Value> = rows
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["event"], "started");
    assert_eq!(events[1]["event"], "completed");
    assert_eq!(events[0]["sub_sid"], events[1]["sub_sid"]);
    assert!(!rows.contains("audit result"));
    assert!(!rows.contains("child task"));
    let parent_sid = events[0]["parent_sid"].as_str().unwrap();
    let sub_sid = events[0]["sub_sid"].as_str().unwrap();
    let transcript = paths
        .subagent_session_dir(&cwd, parent_sid, sub_sid)
        .unwrap()
        .join("transcript.jsonl");
    let transcript = arbitrate_state::session::load_from(&transcript)
        .unwrap()
        .session;
    assert_eq!(transcript.id, sub_sid);
    assert_eq!(transcript.messages.last().unwrap().content, "audit result");
    assert!(
        parent_sessions
            .join(format!("{parent_sid}.jsonl"))
            .is_file()
    );
    assert!(!paths.sessions().exists());

    let reopened = MockHttp::start(vec![text("parent resumed")]);
    assert_ndjson(
        &command(&cwd, &home, &reopened, "agent")
            .env("SEEK_SESSIONS_DIR", &parent_sessions)
            .args(["-resume", parent_sid])
            .output()
            .unwrap(),
    );
    let requests = reopened.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let resumed = body(&requests[0]);
    assert!(resumed["messages"].to_string().contains("parent done"));
    assert!(tool_result(&resumed, "delegate1").starts_with("[agent: completed] audit result"));
    assert!(
        !resumed["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["role"] == "user" && message["content"].to_string().contains("child task")
            })
    );
    assert_eq!(
        fs::read_to_string(paths.subagents_index(&cwd)).unwrap(),
        rows
    );
}

fn named_reply(request: &Recorded) -> Reply {
    let request = body(request);
    match request["model"].as_str().unwrap() {
        "local" if !has_tool_result(&request) => tools(&[
            tool_call(
                0,
                "delegate-glm",
                "agent",
                json!({
                    "description":"verify", "prompt":"GLM private task", "subagent_type":"verifier"
                }),
            ),
            tool_call(
                1,
                "delegate-open-one",
                "agent",
                json!({
                    "description":"open-one", "prompt":"OpenCode child one", "provider":"opencode"
                }),
            ),
            tool_call(
                2,
                "delegate-open-two",
                "agent",
                json!({
                    "description":"open-two", "prompt":"OpenCode child two", "model":"deepseek-v4.1-flash"
                }),
            ),
        ]),
        "local" => text("parent finished"),
        "glm-5.3" => text("GLM verified"),
        "deepseek-v4.1-flash" if !has_tool_result(&request) => tools(&[tool_call(
            0,
            "open-read",
            "read",
            json!({"path":"fixture.txt"}),
        )]),
        "deepseek-v4.1-flash" => text("OpenCode verified"),
        other => panic!("unexpected provider request model {other}"),
    }
}

#[test]
fn named_routes_use_scoped_credentials_and_explicit_fallback_in_production() {
    for dedicated in [true, false] {
        let root = TempRoot::new("named-foreground");
        let cwd = root.project_canonical("repo");
        let home = root.user_root();
        fs::write(cwd.join("fixture.txt"), "subagent read succeeded").unwrap();
        let definitions = cwd.join(".arbitrate").join("agents");
        fs::create_dir_all(&definitions).unwrap();
        fs::write(
            definitions.join("verifier.md"),
            "---\nname: verifier\ndescription: Verifies fixtures.\nprovider: glm\ntools: [read]\n---\nCustom verifier role.\n",
        ).unwrap();
        let server = MockHttp::start_with(named_reply);
        let alternate = MockHttp::start_with(named_reply);
        let unexpected_proxy = MockHttp::start(Vec::new());
        fs::write(
            home.join("config.json"),
            json!({
                "providers":{
                    "glm":{"api_key":"unused-glm-config","base_url":if dedicated {
                        format!("http://{}/wrong-glm-config", alternate.addr)
                    } else { String::new() }},
                    "opencode":{"api_key":"opencode-fixture","base_url":if dedicated {
                        format!("http://{}/opencode", alternate.addr)
                    } else { String::new() }}
                }
            })
            .to_string(),
        )
        .unwrap();
        let mut command = command(&cwd, &home, &server, "agent,read,grep");
        command
            .env("OPENAI_API_KEY", "parent-fixture")
            .env("GLM_API_KEY", "glm-fixture")
            .env("HTTPS_PROXY", format!("http://{}", unexpected_proxy.addr))
            .env("HTTP_PROXY", format!("http://{}", unexpected_proxy.addr));
        if dedicated {
            command.env("GLM_BASE_URL", format!("http://{}/glm", alternate.addr));
        }
        assert_ndjson(&command.output().unwrap());
        assert!(unexpected_proxy.requests.lock().unwrap().is_empty());

        let paths = Paths::from_root(home);
        let index = events(&paths, &cwd);
        assert_eq!(index.len(), 6);
        let started = |description: &str| {
            index
                .iter()
                .find(|event| event["event"] == "started" && event["description"] == description)
                .unwrap()
        };
        let parent_sid = started("verify")["parent_sid"].as_str().unwrap();
        let child_sids = [
            started("open-one")["sub_sid"].as_str().unwrap(),
            started("open-two")["sub_sid"].as_str().unwrap(),
        ];
        assert_ne!(child_sids[0], child_sids[1]);
        assert!(child_sids.iter().all(|sid| *sid != parent_sid));

        let requests = server.requests.lock().unwrap();
        let alternate = alternate.requests.lock().unwrap();
        assert_eq!(requests.len(), if dedicated { 2 } else { 7 });
        assert_eq!(alternate.len(), if dedicated { 5 } else { 0 });
        let parent: Vec<_> = requests
            .iter()
            .filter(|req| body(req)["model"] == "local")
            .collect();
        assert_eq!(parent.len(), 2);
        assert!(parent.iter().all(|req| {
            req.path == "/chat" && header(req, "authorization") == Some("Bearer parent-fixture")
        }));
        let first = body(parent[0]);
        let agent = first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["function"]["name"] == "agent")
            .unwrap();
        let variants = &agent["function"]["parameters"]["properties"]["subagent_type"]["enum"];
        assert!(variants.as_array().unwrap().contains(&json!("verifier")));
        assert!(
            agent["function"]["description"]
                .as_str()
                .unwrap()
                .contains("verifier")
        );
        let final_parent = body(parent[1]);
        for (id, summary) in [
            ("delegate-glm", "[agent: completed] GLM verified"),
            ("delegate-open-one", "[agent: completed] OpenCode verified"),
            ("delegate-open-two", "[agent: completed] OpenCode verified"),
        ] {
            assert!(
                tool_result(&final_parent, id).starts_with(summary),
                "{final_parent}"
            );
        }
        let parent_history = final_parent["messages"].as_array().unwrap();
        assert!(!parent_history.iter().any(|message| {
            message["role"] == "user" && message["content"].to_string().contains("private task")
        }));
        assert!(!final_parent.to_string().contains("subagent read succeeded"));

        let routed = if dedicated { &alternate } else { &requests };
        let glm: Vec<_> = routed
            .iter()
            .filter(|req| body(req)["model"] == "glm-5.3")
            .collect();
        assert_eq!(glm.len(), 1);
        assert_eq!(glm[0].path, if dedicated { "/glm" } else { "/chat" });
        assert_eq!(header(glm[0], "authorization"), Some("Bearer glm-fixture"));
        let glm_body = body(glm[0]);
        assert_eq!(tool_names(&glm_body), ["read"]);
        assert!(
            glm_body["messages"]
                .to_string()
                .contains("Custom verifier role.")
        );
        assert!(
            glm_body["messages"]
                .to_string()
                .contains("GLM private task")
        );
        assert!(!glm_body["messages"].to_string().contains("parent private"));

        let opencode: Vec<_> = routed
            .iter()
            .filter(|req| body(req)["model"] == "deepseek-v4.1-flash")
            .collect();
        assert_eq!(opencode.len(), 4);
        assert!(
            opencode
                .iter()
                .all(|req| { req.path == if dedicated { "/opencode" } else { "/chat" } })
        );
        assert!(
            opencode
                .iter()
                .all(|req| { header(req, "authorization") == Some("Bearer opencode-fixture") })
        );
        for (sid, task) in child_sids
            .into_iter()
            .zip(["OpenCode child one", "OpenCode child two"])
        {
            let rounds: Vec<_> = opencode
                .iter()
                .filter(|req| header(req, "x-opencode-session") == Some(sid))
                .map(|req| body(req))
                .collect();
            assert_eq!(rounds.len(), 2, "{sid}");
            assert!(
                rounds
                    .iter()
                    .all(|request| request["messages"].to_string().contains(task))
            );
            assert!(tool_result(&rounds[1], "open-read").contains("subagent read succeeded"));
        }
    }
}

#[test]
fn a_missing_named_key_does_not_reuse_the_parent_credentials_or_endpoint() {
    let root = TempRoot::new("missing-foreground-key");
    let cwd = root.project_canonical("repo");
    let home = root.user_root();
    let fallback = MockHttp::start(Vec::new());
    let parent = MockHttp::start(vec![
        delegate(json!({"description":"missing", "prompt":"child task", "provider":"opencode"})),
        text("parent handled failure"),
    ]);
    let output = command(&cwd, &home, &parent, "agent")
        .env("OPENAI_API_KEY", "never-forward-this-parent-key")
        .env(
            "OPENCODE_BASE_URL",
            format!("http://{}/child", fallback.addr),
        )
        .output()
        .unwrap();
    assert_ndjson(&output);
    let requests = parent.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(fallback.requests.lock().unwrap().is_empty());
    let followup = body(&requests[1]);
    let result = tool_result(&followup, "delegate1");
    assert!(
        result.starts_with("[agent: failed reason=spawn_error]"),
        "{result}"
    );
    assert!(result.to_lowercase().contains("opencode"), "{result}");
    assert!(result.to_lowercase().contains("key"), "{result}");
    assert!(
        !result.contains("never-forward-this-parent-key"),
        "{result}"
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("never-forward-this-parent-key"));
    let index = events(&Paths::from_root(home), &cwd);
    assert_eq!(index.len(), 2);
    assert_eq!(index[0]["event"], "started");
    assert_eq!(index[1]["event"], "failed");
    assert_eq!(index[1]["reason"], "spawn_error");
    assert_eq!(index[0]["sub_sid"], index[1]["sub_sid"]);
}

#[test]
fn named_deepseek_keeps_the_parent_client_or_builds_from_its_own_key() {
    for parent in ["deepseek", "compatible"] {
        let root = TempRoot::new("named-deepseek");
        let server = MockHttp::start(vec![
            delegate(
                json!({"description":"deepseek", "prompt":"named child", "provider":"deepseek"}),
            ),
            text("DeepSeek child done"),
            text("parent done"),
        ]);
        let base = format!("http://{}/flag", server.addr);
        let output = host::command(
            &root,
            &server,
            &[
                "-provider",
                parent,
                "-base-url",
                &base,
                "-model",
                if parent == "deepseek" {
                    "deepseek-flash"
                } else {
                    "local"
                },
                "-tools",
                "agent",
                "-no-suggest",
                "-json",
                "-p",
                "parent private",
            ],
        )
        .env("OPENAI_API_KEY", "parent-fixture")
        .env("DEEPSEEK_API_KEY", "deepseek-fixture")
        .output()
        .unwrap();
        assert!(output.status.success(), "{output:?}");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 3, "{parent}");
        let child = &requests[1];
        assert_eq!(child.path, "/chat/completions");
        assert_eq!(
            header(child, "authorization"),
            Some("Bearer deepseek-fixture")
        );
        let child = body(child);
        assert_eq!(child["model"], "deepseek-flash");
        assert!(child["messages"].to_string().contains("named child"));
        assert!(!child["messages"].to_string().contains("parent private"));
        let first = &requests[0];
        assert_eq!(
            header(first, "authorization"),
            Some(if parent == "deepseek" {
                "Bearer deepseek-fixture"
            } else {
                "Bearer parent-fixture"
            })
        );
        assert!(
            tool_result(&body(&requests[2]), "delegate1")
                .starts_with("[agent: completed] DeepSeek child done")
        );
    }
}

fn git(cwd: &Path, home: &Path, args: &[&str]) -> String {
    let output = support::isolated_command("git")
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn two_foreground_worktrees_overlap_and_settle_clean_and_dirty_independently() {
    let root = TempRoot::new("parallel-foreground-trees");
    let cwd = root.project_canonical("repo");
    let home = root.user_root();
    git(&cwd, &home, &["init", "-q"]);
    fs::write(cwd.join("tracked.txt"), "parent original").unwrap();
    fs::write(cwd.join(".gitignore"), "/.arbitrate/\n").unwrap();
    git(&cwd, &home, &["add", "--", "tracked.txt", ".gitignore"]);
    git(
        &cwd,
        &home,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "-q",
            "-m",
            "Fixture",
        ],
    );
    let baseline = git(&cwd, &home, &["rev-parse", "HEAD"]);
    let children_arrived = Arc::new((Mutex::new(0), Condvar::new()));
    let gate = children_arrived.clone();
    let server = MockHttp::start_with(move |request| {
        let request = body(request);
        let user = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "user")
            .unwrap()["content"]
            .to_string();
        if user.contains("parent private") {
            return if has_tool_result(&request) {
                text("parent done")
            } else {
                tools(&[
                    tool_call(
                        0,
                        "clean-id",
                        "agent",
                        json!({
                            "description":"clean child", "prompt":"keep clean", "isolation":"worktree"
                        }),
                    ),
                    tool_call(
                        1,
                        "dirty-id",
                        "agent",
                        json!({
                            "description":"dirty child", "prompt":"create local fixture", "isolation":"worktree"
                        }),
                    ),
                ])
            };
        }
        if has_tool_result(&request) {
            assert!(
                tool_result(&request, "write-child").starts_with("wrote "),
                "{request}"
            );
            return text("dirty result");
        }
        let (arrived, wake) = &*gate;
        let mut count = arrived.lock().unwrap();
        *count += 1;
        wake.notify_all();
        let (count, _) = wake
            .wait_timeout_while(count, Duration::from_secs(10), |n| *n < 2)
            .unwrap();
        if *count != 2 {
            return Reply::Json {
                status: 400,
                body: "children did not overlap".into(),
            };
        }
        if user.contains("keep clean") {
            text("clean result")
        } else {
            assert!(user.contains("create local fixture"), "{request}");
            tools(&[tool_call(
                0,
                "write-child",
                "write",
                json!({
                    "path":"child.txt", "content":"isolated changes"
                }),
            )])
        }
    });
    let output = command(&cwd, &home, &server, "agent,write")
        .env("HOME", &home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-yolo")
        .output()
        .unwrap();
    assert_ndjson(&output);
    assert_eq!(*children_arrived.0.lock().unwrap(), 2);
    let paths = Paths::from_root(home.clone());
    let index = events(&paths, &cwd);
    assert_eq!(index.len(), 4);
    assert_eq!(
        index
            .iter()
            .filter(|event| event["event"] == "completed")
            .count(),
        2
    );
    let child_path = |description: &str| -> PathBuf {
        PathBuf::from(
            index
                .iter()
                .find(|event| event["description"] == description)
                .unwrap()["worktree_path"]
                .as_str()
                .unwrap(),
        )
    };
    let clean = child_path("clean child");
    let dirty = child_path("dirty child");
    assert_ne!(clean, dirty);
    assert!(!clean.exists(), "clean worktree remains at {clean:?}");
    assert_eq!(
        fs::read_to_string(dirty.join("child.txt")).unwrap(),
        "isolated changes"
    );
    assert_eq!(
        fs::read_to_string(cwd.join("tracked.txt")).unwrap(),
        "parent original"
    );
    assert!(!cwd.join("child.txt").exists());
    assert!(git(&cwd, &home, &["status", "--porcelain"]).is_empty());
    assert_eq!(git(&cwd, &home, &["rev-parse", "HEAD"]), baseline);
    let dirty_branch = git(&dirty, &home, &["branch", "--show-current"]);
    let clean_branch = format!(
        "arbitrate/wt/{}",
        clean.file_name().unwrap().to_string_lossy()
    );
    assert!(dirty_branch.starts_with("arbitrate/wt/"));
    assert_ne!(dirty_branch.trim(), clean_branch);
    let refs = git(&cwd, &home, &["branch", "--list", &clean_branch]);
    assert!(refs.contains(&clean_branch), "{refs}");

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    let next_parent = body(requests.last().unwrap());
    let clean_result = tool_result(&next_parent, "clean-id");
    assert!(
        clean_result.starts_with("[agent: completed] clean result"),
        "{clean_result}"
    );
    assert!(!clean_result.contains("worktree:"), "{clean_result}");
    let dirty_result = tool_result(&next_parent, "dirty-id");
    assert!(
        dirty_result.starts_with("[agent: completed] dirty result"),
        "{dirty_result}"
    );
    assert!(
        dirty_result.contains(&format!(
            "worktree: {} (branch {}, 1 changes)",
            dirty.display(),
            dirty_branch.trim()
        )),
        "{dirty_result}"
    );
}

#[test]
fn resumed_parent_preserves_locked_cost_and_usage_without_double_counting() {
    use arbitrate_core::pricing::{self, Tier};
    use arbitrate_core::types::Usage;

    let root = TempRoot::new("resume-locked-cost");
    let cwd = root.project_canonical("repo");
    let home = root.user_root();
    let parent_sessions = root.path.join("parent-sessions");
    let server = MockHttp::start(vec![
        delegate(json!({"description":"cost-child","prompt":"child work"})),
        text("child done"),
        text("parent done"),
    ]);

    let output = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", &home)
        .env("SEEK_SESSIONS_DIR", &parent_sessions)
        .env("SEEK_OPENCODE_CATALOG", "0")
        .current_dir(&cwd)
        .args([
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/chat", server.addr),
            "-model",
            "deepseek-v4.1-flash",
            "-tools",
            "agent",
            "-no-suggest",
            "-json",
            "-p",
            "run child",
        ])
        .output()
        .unwrap();
    assert_ndjson(&output);

    let paths = Paths::from_root(&home);
    let idx = events(&paths, &cwd);
    assert_eq!(idx.len(), 2);
    let parent_sid = idx[0]["parent_sid"].as_str().unwrap();
    let parent_file = parent_sessions.join(format!("{parent_sid}.jsonl"));
    let saved = arbitrate_state::session::load_from(&parent_file)
        .unwrap()
        .session;

    let one_turn_usage = Usage {
        prompt_tokens: 11,
        prompt_cache_hit_tokens: 0,
        prompt_cache_miss_tokens: 11,
        completion_tokens: 2,
        total_tokens: 13,
    };
    let one_turn_cost = pricing::cost("deepseek-v4.1-flash", Tier::Standard, &one_turn_usage);
    assert_eq!(saved.usage.prompt_tokens, 33);
    assert_eq!(saved.usage.completion_tokens, 6);
    assert_eq!(saved.usage.total_tokens, 39);
    assert!((saved.cumulative_cost_usd - 3.0 * one_turn_cost).abs() < 1e-12);

    // 1. Resuming with --no-save preserves disk file and avoids double-counting child usage.
    let nosave_server = MockHttp::start(vec![text("resumed nosave")]);
    let nosave_out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", &home)
        .env("SEEK_SESSIONS_DIR", &parent_sessions)
        .env("SEEK_OPENCODE_CATALOG", "0")
        .current_dir(&cwd)
        .args([
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/chat", nosave_server.addr),
            "-model",
            "deepseek-v4.1-flash",
            "-tools",
            "read",
            "-no-suggest",
            "-no-save",
            "-json",
            "-resume",
            parent_sid,
            "-p",
            "follow up nosave",
        ])
        .output()
        .unwrap();
    assert_ndjson(&nosave_out);
    let nosave_end: Value = std::str::from_utf8(&nosave_out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|row| row["type"] == "agent_end")
        .unwrap();
    assert_eq!(nosave_end["prompt_tokens"], 44);
    assert_eq!(nosave_end["completion_tokens"], 8);
    let still_saved = arbitrate_state::session::load_from(&parent_file)
        .unwrap()
        .session;
    assert_eq!(still_saved.usage, saved.usage);
    assert!((still_saved.cumulative_cost_usd - saved.cumulative_cost_usd).abs() < 1e-12);

    // 2. Saved resume advances cumulative_cost_usd & usage by only the new parent turn.
    let resumed_server = MockHttp::start(vec![text("resumed saved")]);
    let resumed_out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", &home)
        .env("SEEK_SESSIONS_DIR", &parent_sessions)
        .env("SEEK_OPENCODE_CATALOG", "0")
        .current_dir(&cwd)
        .args([
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/chat", resumed_server.addr),
            "-model",
            "deepseek-v4.1-flash",
            "-tools",
            "agent",
            "-no-suggest",
            "-json",
            "-resume",
            parent_sid,
            "-p",
            "follow up saved",
        ])
        .output()
        .unwrap();
    assert_ndjson(&resumed_out);
    let resumed = arbitrate_state::session::load_from(&parent_file)
        .unwrap()
        .session;
    assert_eq!(resumed.usage.prompt_tokens, saved.usage.prompt_tokens + 11);
    assert_eq!(
        resumed.usage.completion_tokens,
        saved.usage.completion_tokens + 2
    );
    assert_eq!(resumed.usage.total_tokens, saved.usage.total_tokens + 13);
    assert!(
        (resumed.cumulative_cost_usd - (saved.cumulative_cost_usd + one_turn_cost)).abs() < 1e-12,
        "expected {}, got {}",
        saved.cumulative_cost_usd + one_turn_cost,
        resumed.cumulative_cost_usd
    );
}

#[test]
fn json_mode_emits_definition_config_route_and_unknown_tool_warnings_to_stderr_only() {
    let root = TempRoot::new("json-warnings-stderr");
    let cwd = root.project_canonical("repo");
    let home = root.user_root();
    let agents_dir = cwd.join(".arbitrate").join("agents");
    fs::create_dir_all(&agents_dir).unwrap();
    fs::write(
        agents_dir.join("broken.md"),
        "---\ndescription: Broken definition\ntools: [agent]\n---\nForbidden tool\n",
    )
    .unwrap();
    fs::write(
        agents_dir.join("unknown-tool.md"),
        "---\ndescription: Unknown tool definition\ntools: [read, no_such_tool]\n---\nCustom role\n",
    )
    .unwrap();
    fs::write(
        home.join("config.json"),
        json!({
            "agents": {
                "explore": { "provider": "bogus-provider", "effort": "extreme" },
                "unknown-clone": { "provider": "glm" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let server = MockHttp::start(vec![text("clean json reply")]);
    let output = command(&cwd, &home, &server, "agent,read")
        .output()
        .unwrap();
    assert_ndjson(&output);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("broken.md"), "{stderr}");
    assert!(
        stderr.contains("unknown-tool.md") && stderr.contains("no_such_tool"),
        "{stderr}"
    );
    assert!(
        stderr.contains("bogus-provider") && stderr.contains("unknown-clone"),
        "{stderr}"
    );
}

fn command_with(
    cwd: &Path,
    home: &Path,
    sessions: &Path,
    server: &MockHttp,
    tool_names: &str,
    prompt: &str,
) -> Command {
    let mut command = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
    command
        .env("SEEK_HOME", home)
        .env("SEEK_SESSIONS_DIR", sessions)
        .env("SEEK_OPENCODE_CATALOG", "0")
        .current_dir(cwd)
        .args([
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/chat", server.addr),
            "-model",
            "local",
            "-tools",
            tool_names,
            "-no-suggest",
            "-json",
            "-p",
            prompt,
        ]);
    command
}

fn wait_for_subagent_event(
    index_path: &Path,
    timeout: Duration,
    pred: impl Fn(&Value) -> bool,
) -> Option<Value> {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(index_path) {
            for line in raw.lines() {
                if let Ok(val) = serde_json::from_str::<Value>(line)
                    && pred(&val)
                {
                    return Some(val);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

#[test]
fn persistent_background_spawn_injects_context_on_next_turn_and_supports_continuation() {
    let root = TempRoot::new("bg-e2e-resume-continue");
    let cwd = root.project_canonical("repo");
    let home = root.user_root();
    let sessions = root.path.join("parent-sessions");
    let paths = Paths::from_root(&home);
    let index_path = paths.subagents_index(&cwd);

    let index_for_server = index_path.clone();
    let server1 = MockHttp::start_with(move |recorded| {
        let req = body(recorded);
        let msg_str = req["messages"].to_string();
        if !has_tool_result(&req)
            && msg_str.contains("bg child task")
            && !msg_str.contains("parent private")
        {
            text("bg child secret result")
        } else if !has_tool_result(&req) && msg_str.contains("parent private") {
            delegate(json!({
                "description": "bg audit",
                "prompt": "bg child task",
                "run_in_background": true
            }))
        } else if has_tool_result(&req) {
            let res = tool_result(&req, "delegate1");
            assert!(
                res.starts_with("[agent: background started sub-sid="),
                "{res}"
            );
            let completed =
                wait_for_subagent_event(&index_for_server, Duration::from_secs(10), |ev| {
                    ev["event"] == "completed"
                });
            assert!(
                completed.is_some(),
                "background subagent never wrote completed event"
            );
            text("parent round 1 done")
        } else {
            panic!("unexpected round 1 request: {req}");
        }
    });

    let out1 = command_with(&cwd, &home, &sessions, &server1, "agent", "parent private")
        .output()
        .unwrap();
    assert_ndjson(&out1);

    let idx1 = events(&paths, &cwd);
    assert_eq!(idx1.len(), 2, "{idx1:?}");
    assert_eq!(idx1[0]["event"], "started");
    assert_eq!(idx1[0]["background"], true);
    assert_eq!(idx1[1]["event"], "completed");
    assert_eq!(idx1[0]["sub_sid"], idx1[1]["sub_sid"]);
    let parent_sid = idx1[0]["parent_sid"].as_str().unwrap().to_owned();
    let sub_sid = idx1[0]["sub_sid"].as_str().unwrap().to_owned();

    let sub_sid_for_server = sub_sid.clone();
    let server2 = MockHttp::start_with(move |recorded| {
        let req = body(recorded);
        let msg_str = req["messages"].to_string();
        let has_delegate2 = req["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool" && m["tool_call_id"] == "delegate2");
        if !has_tool_result(&req)
            && msg_str.contains("continue child task")
            && !msg_str.contains("next parent turn")
        {
            assert!(msg_str.contains("bg child task"), "{req}");
            assert!(msg_str.contains("bg child secret result"), "{req}");
            assert!(!msg_str.contains("parent private"), "{req}");
            assert!(!msg_str.contains("next parent turn"), "{req}");
            text("continued child result")
        } else if !has_delegate2 && msg_str.contains("next parent turn") {
            let msgs = req["messages"].as_array().unwrap();
            let ctx_msg = msgs
                .iter()
                .find(|m| {
                    m["role"] == "user"
                        && m["content"]
                            .as_str()
                            .is_some_and(|c| c.starts_with("<context>\n[agent: background done"))
                })
                .unwrap_or_else(|| panic!("missing injected <context> user message: {req}"))
                ["content"]
                .as_str()
                .unwrap();
            assert!(
                ctx_msg.starts_with(&format!(
                    "<context>\n[agent: background done sub-sid={sub_sid_for_server}]"
                )),
                "unexpected injected context: {ctx_msg}"
            );
            assert!(ctx_msg.contains("</context>"), "{ctx_msg}");
            assert!(ctx_msg.contains("bg child secret result"), "{ctx_msg}");
            tools(&[tool_call(
                0,
                "delegate2",
                "agent",
                json!({
                    "session_id": sub_sid_for_server,
                    "prompt": "continue child task"
                }),
            )])
        } else if has_delegate2 {
            let res = tool_result(&req, "delegate2");
            assert!(
                res.starts_with("[agent: completed] continued child result"),
                "{res}"
            );
            assert!(res.contains("resumed-from:"), "{res}");
            text("parent round 2 done")
        } else {
            panic!("unexpected round 2 request: {req}");
        }
    });

    let out2 = command_with(
        &cwd,
        &home,
        &sessions,
        &server2,
        "agent",
        "next parent turn",
    )
    .args(["-resume", &parent_sid])
    .output()
    .unwrap();
    assert_ndjson(&out2);
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    assert!(
        stderr2.contains(
            "subagent: 1 background notice(s) from a prior session — delivered on your next message"
        ),
        "{stderr2}"
    );

    let idx2 = events(&paths, &cwd);
    assert!(
        idx2.iter()
            .any(|ev| ev["event"] == "notified" && ev["sub_sid"] == sub_sid),
        "{idx2:?}"
    );
    let continued_start = idx2
        .iter()
        .find(|ev| ev["event"] == "started" && ev["resumed_from"] == sub_sid)
        .unwrap_or_else(|| panic!("missing continued started event: {idx2:?}"));
    let sub_sid_2 = continued_start["sub_sid"].as_str().unwrap();
    assert_ne!(sub_sid_2, sub_sid);
    assert!(
        idx2.iter()
            .any(|ev| ev["event"] == "completed" && ev["sub_sid"] == sub_sid_2),
        "{idx2:?}"
    );
}

#[test]
fn startup_orphan_reconciliation_respects_cross_process_d08_lock_and_keeps_json_clean() {
    use std::process::Stdio;

    let root = TempRoot::new("orphan-d08-lock");
    let cwd = root.project_canonical("repo");
    let home = root.user_root();
    let sessions = root.path.join("sessions");
    let paths = Paths::from_root(&home);
    let index_path = paths.subagents_index(&cwd);

    // 1. Seed P_dead as a committed session on disk.
    let seed_server = MockHttp::start(vec![text("dead seeded")]);
    let seed_out = command_with(&cwd, &home, &sessions, &seed_server, "agent", "seed dead")
        .output()
        .unwrap();
    assert_ndjson(&seed_out);
    let store = arbitrate_state::session::Store::at(&sessions).unwrap();
    let (saved_list, load_errs) = store.list().unwrap();
    assert!(load_errs.is_empty(), "{load_errs:?}");
    assert_eq!(saved_list.len(), 1);
    let p_dead = saved_list[0].id.clone();

    // 2. Resume P_dead to spawn a background child, then SIGKILL/terminate it so Active remains with dead D08 lock.
    let release_dead = Arc::new((Mutex::new(false), Condvar::new()));
    let release_dead_srv = release_dead.clone();
    let dead_server = MockHttp::start_with(move |recorded| {
        let req = body(recorded);
        let msg_str = req["messages"].to_string();
        if !has_tool_result(&req) && msg_str.contains("spawn dead bg") {
            delegate(json!({
                "description": "dead bg job",
                "prompt": "dead child work",
                "run_in_background": true
            }))
        } else {
            Reply::PausedHeaders {
                release: release_dead_srv.clone(),
            }
        }
    });
    let mut child_dead = command_with(
        &cwd,
        &home,
        &sessions,
        &dead_server,
        "agent",
        "spawn dead bg",
    )
    .args(["-resume", &p_dead])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let dead_started = wait_for_subagent_event(&index_path, Duration::from_secs(10), |ev| {
        ev["event"] == "started" && ev["parent_sid"] == p_dead
    })
    .expect("P_dead never wrote started event");
    let dead_sub_sid = dead_started["sub_sid"].as_str().unwrap().to_owned();
    let _ = child_dead.kill();
    let _ = child_dead.wait();
    *release_dead.0.lock().unwrap() = true;
    release_dead.1.notify_all();

    // 3. Start P_alive in a separate live child process holding its own D08 .lock and an Active background child.
    let release_alive = Arc::new((Mutex::new(false), Condvar::new()));
    let release_alive_srv = release_alive.clone();
    let alive_done_sse = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"delta":{"content":"alive done"},"finish_reason":"stop"}],"usage":{"prompt_tokens":11,"completion_tokens":2,"total_tokens":13}})
    );
    let alive_server = MockHttp::start_with(move |recorded| {
        let req = body(recorded);
        let msg_str = req["messages"].to_string();
        if !has_tool_result(&req) && msg_str.contains("spawn alive bg") {
            delegate(json!({
                "description": "alive bg job",
                "prompt": "alive child work",
                "run_in_background": true
            }))
        } else {
            Reply::SseAfterRelease {
                release: release_alive_srv.clone(),
                body: alive_done_sse.clone(),
            }
        }
    });
    let child_alive = command_with(
        &cwd,
        &home,
        &sessions,
        &alive_server,
        "agent",
        "spawn alive bg",
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    let alive_started = wait_for_subagent_event(&index_path, Duration::from_secs(10), |ev| {
        ev["event"] == "started" && ev["parent_sid"] != p_dead
    })
    .expect("P_alive never wrote started event");
    let p_alive = alive_started["parent_sid"].as_str().unwrap().to_owned();
    let alive_sub_sid = alive_started["sub_sid"].as_str().unwrap().to_owned();
    assert_ne!(p_alive, p_dead);

    // 4. Resume P_dead while P_alive is still holding its D08 lock.
    let dead_sub_for_srv = dead_sub_sid.clone();
    let resume_server = MockHttp::start_with(move |recorded| {
        let req = body(recorded);
        let msgs = req["messages"].as_array().unwrap();
        let ctx_msg = msgs
            .iter()
            .find(|m| {
                m["role"] == "user"
                    && m["content"]
                        .as_str()
                        .is_some_and(|c| c.starts_with("<context>\n[agent: background lost"))
            })
            .unwrap_or_else(|| panic!("missing orphan <context> message: {req}"))["content"]
            .as_str()
            .unwrap();
        assert!(
            ctx_msg.starts_with(&format!(
                "<context>\n[agent: background lost sub-sid={dead_sub_for_srv}] status=orphaned"
            )),
            "unexpected orphan backfill prompt: {ctx_msg}"
        );
        assert!(ctx_msg.contains("dead bg job"), "{ctx_msg}");
        assert!(
            ctx_msg.contains("owning process died before this run finished"),
            "{ctx_msg}"
        );
        assert!(
            msgs.last().unwrap()["content"]
                .as_str()
                .unwrap()
                .contains("after orphan"),
            "{req}"
        );
        text("orphan recovered")
    });
    let out_resume = command_with(
        &cwd,
        &home,
        &sessions,
        &resume_server,
        "agent",
        "after orphan",
    )
    .args(["-resume", &p_dead])
    .output()
    .unwrap();
    assert_ndjson(&out_resume);
    let stderr_resume = String::from_utf8_lossy(&out_resume.stderr);
    assert!(
        stderr_resume.contains(
            "subagent: 1 background notice(s) from a prior session — delivered on your next message"
        ),
        "{stderr_resume}"
    );

    // Verify P_dead record is orphaned + notified, while P_alive remains purely active.
    let idx = events(&paths, &cwd);
    assert!(
        idx.iter()
            .any(|ev| ev["event"] == "orphaned" && ev["sub_sid"] == dead_sub_sid),
        "{idx:?}"
    );
    assert!(
        idx.iter()
            .any(|ev| ev["event"] == "notified" && ev["sub_sid"] == dead_sub_sid),
        "{idx:?}"
    );
    let alive_events: Vec<_> = idx
        .iter()
        .filter(|ev| ev["sub_sid"] == alive_sub_sid)
        .collect();
    assert_eq!(alive_events.len(), 1, "{alive_events:?}");
    assert_eq!(alive_events[0]["event"], "started");

    // 5. Release P_alive cleanly and confirm it finishes.
    *release_alive.0.lock().unwrap() = true;
    release_alive.1.notify_all();
    let out_alive = child_alive.wait_with_output().unwrap();
    assert_ndjson(&out_alive);
}

#[test]
fn headless_exit_cancels_and_drains_paused_background_subagent_cleanly() {
    let root = TempRoot::new("headless-drain-bg");
    let cwd = root.project_canonical("repo");
    let home = root.user_root();
    let sessions = root.path.join("sessions");
    let paths = Paths::from_root(&home);

    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let child_entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release_srv = release.clone();
    let child_entered_srv = child_entered.clone();
    let child_entered_parent = child_entered.clone();

    let server = MockHttp::start_with(move |recorded| {
        let req = body(recorded);
        let msg_str = req["messages"].to_string();
        if !has_tool_result(&req)
            && msg_str.contains("hang child")
            && !msg_str.contains("parent private")
        {
            *child_entered_srv.0.lock().unwrap() = true;
            child_entered_srv.1.notify_all();
            Reply::PausedHeaders {
                release: release_srv.clone(),
            }
        } else if !has_tool_result(&req) && msg_str.contains("parent private") {
            delegate(json!({
                "description": "slow bg",
                "prompt": "hang child",
                "run_in_background": true
            }))
        } else if has_tool_result(&req) {
            let (entered, wake) = &*child_entered_parent;
            let guard = entered.lock().unwrap();
            let (guard, _) = wake
                .wait_timeout_while(guard, Duration::from_secs(10), |ready| !*ready)
                .unwrap();
            assert!(*guard, "background child never reached HTTP server");
            let res = tool_result(&req, "delegate1");
            assert!(
                res.starts_with("[agent: background started sub-sid="),
                "{res}"
            );
            text("parent finished immediately")
        } else {
            panic!("unexpected request: {req}");
        }
    });

    let output = command_with(&cwd, &home, &sessions, &server, "agent", "parent private")
        .output()
        .unwrap();
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert_ndjson(&output);

    let idx = events(&paths, &cwd);
    assert_eq!(idx.len(), 2, "{idx:?}");
    assert_eq!(idx[0]["event"], "started");
    assert_eq!(idx[0]["background"], true);
    assert_eq!(idx[1]["event"], "failed");
    assert_eq!(idx[1]["reason"], "canceled");
    assert_eq!(idx[0]["sub_sid"], idx[1]["sub_sid"]);
}
