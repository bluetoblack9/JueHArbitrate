mod support;
use support::{TempRoot, isolated_command};

#[test]
fn lanes_route_and_validate() {
    let root = TempRoot::new("unattended");
    for (args, code, diagnostic) in [
        (vec!["goal"], 1, "usage: arbitrate goal run"),
        (vec!["goal", "run", "  "], 1, "usage: arbitrate goal run"),
        (
            vec!["-p", "ignored", "autopilot", "start", "x"],
            1,
            "usage: arbitrate autopilot run",
        ),
        (
            vec!["--no-save", "autopilot", "run", "x"],
            1,
            "requires a saved session",
        ),
        (vec!["autopilot", "run", "x"], 1, "requires a saved session"),
        (
            vec![
                "-provider=compatible",
                "-base-url=http://127.0.0.1:1",
                "goal",
                "run",
                "x",
            ],
            1,
            "goal requires a DeepSeek provider",
        ),
        (vec!["-tools=bogus", "goal", "run", "x"], 2, "bogus"),
        (
            vec!["-plan", "-yolo", "goal", "run", "x"],
            1,
            "mutually exclusive",
        ),
    ] {
        assert!(
            !arbitrate::cli::is_interactive_invocation(
                &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                true
            ),
            "{args:?}"
        );
        let out = isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
            .current_dir(root.project("cwd"))
            .env("SEEK_HOME", root.path.join("home"))
            .env("DEEPSEEK_API_KEY", "fixture")
            .env("SEEK_OPENCODE_CATALOG", "0")
            .args(&args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
        assert!(
            out.stdout.is_empty() && String::from_utf8_lossy(&out.stderr).contains(diagnostic),
            "{args:?}: {out:?}"
        );
    }
}

#[path = "support/host.rs"]
mod host;
use arbitrate_state::session::{Session, Store};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};
use support::{
    mock_http::{MockHttp, Reply},
    snapshot_tree,
};

fn chat(content: Value) -> Reply {
    Reply::Json {status:200,body:json!({"choices":[{"message":{"role":"assistant","content":content.to_string()},"finish_reason":"stop"}]}).to_string()}
}

#[test]
fn review_unborn_head_rejected_before_split() {
    let root = TempRoot::new("unborn");
    assert!(
        isolated_command("git")
            .current_dir(root.project("cwd"))
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    let server = MockHttp::start(vec![chat(json!([]))]);
    let out = host::command(&root, &server, &["autopilot", "run", "dispatch"])
        .env("DEEPSEEK_API_KEY", "fixture")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    // The libtest child emits its own harness banner on stdout.
    assert!(!String::from_utf8_lossy(&out.stdout).contains("autopilot"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("requires a saved session"));
    assert!(server.requests.lock().unwrap().is_empty());
    assert!(!root.path.join("sessions").exists());
}

fn work() -> Reply {
    let event = json!({"choices":[{"delta":{"content":"work done"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}});
    Reply::Sse {
        chunks: vec![format!("data: {event}\n\ndata: [DONE]\n\n")],
        delay_ms: 0,
    }
}

#[test]
fn goal_canceled_during_judge_preserves_worker_for_ordinary_resume() {
    let root = TempRoot::new("goal-canceled");
    let cwd = root.project_canonical("cwd");
    let sessions = root.path.join("sessions");
    let store = Store::at(&sessions).unwrap();
    let session = Session::new("prior-model", cwd.to_str().unwrap(), "", false, false).unwrap();
    let id = session.id.clone();
    drop(store.create(session).unwrap());

    let path = sessions.join(format!("{id}.jsonl"));
    let marker = root.path.join("judge-started");
    let judge_marker = marker.clone();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let judge_release = release.clone();
    let server = MockHttp::start_with(move |request| {
        let body: Value = serde_json::from_str(&request.body).unwrap();
        if body["stream"] == true {
            return work();
        }
        // Snapshot the persisted worker turn before allowing root cancellation.
        fs::copy(&path, &judge_marker).unwrap();
        let released = judge_release.0.lock().unwrap();
        let _wait = judge_release
            .1
            .wait_timeout_while(released, Duration::from_secs(60), |released| !*released)
            .unwrap();
        Reply::Hangup
    });
    let notice = root.path.join("notice");
    let out = host::command(&root, &server, &["-resume", &id, "goal", "run", "finish"])
        .env("DEEPSEEK_API_KEY", "fixture")
        .env("TEST_CANCEL_FILE", &marker)
        .env("TEST_NOTIFICATION", &notice)
        .output();
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    let out = out.unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .ends_with("goal stopped (canceled) — 1 turn(s), 7 tok\n"),
        "{out:?}"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("goal: turn 1 (tools 0) … judge error: judge request canceled"),
        "{out:?}"
    );
    assert_eq!(
        fs::read_to_string(notice).unwrap(),
        "goal.stopped\narbitrate goal stopped — finish\nstopped (canceled) after 1 turn(s), 7 tok\n"
    );
    {
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let judge: Value = serde_json::from_str(&requests[1].body).unwrap();
        assert_ne!(judge["stream"], true);
        assert!(requests[1].body.contains("work done"));
    }
    let snapshot = fs::read_to_string(marker).unwrap();
    let header: Value = serde_json::from_str(snapshot.lines().next().unwrap()).unwrap();
    assert_eq!(header["turns"], 1);
    assert_ne!(header["yolo"], true);
    let saved = store.load(&id).unwrap().session;
    assert!(!saved.yolo && saved.goal.is_empty());
    assert_eq!(saved.turns, 1);
    assert_eq!(saved.messages.len(), 2);

    let write_call = json!({"choices":[{"delta":{"tool_calls":[{
        "index":0,"id":"resume-write","type":"function",
        "function":{"name":"write","arguments":json!({"path":"../outside.txt","content":"blocked"}).to_string()}
    }]},"finish_reason":"tool_calls"}]});
    let resume = MockHttp::start(vec![
        Reply::Sse {
            chunks: vec![format!("data: {write_call}\n\ndata: [DONE]\n\n")],
            delay_ms: 0,
        },
        work(),
    ]);
    let out = host::command(
        &root,
        &resume,
        &["-resume", &id, "-p", "ordinary", "-tools", "write"],
    )
    .env("DEEPSEEK_API_KEY", "fixture")
    .output()
    .unwrap();
    assert!(out.status.success(), "{out:?}");
    let requests = resume.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let first: Value = serde_json::from_str(&requests[0].body).unwrap();
    let messages = first["messages"].as_array().unwrap();
    assert_eq!(
        messages[messages.len() - 3..]
            .iter()
            .map(|message| (message["role"].as_str(), message["content"].as_str()))
            .collect::<Vec<_>>(),
        [
            (
                Some("user"),
                Some(
                    "finish\n\n[Mode: yolo — write, edit, and bash are unrestricted.]\n\n[Workflow: grep→read(offset,limit≤50). edit→read first.]"
                )
            ),
            (Some("assistant"), Some("work done")),
            (
                Some("user"),
                Some("ordinary\n\n[Workflow: grep→read(offset,limit≤50). edit→read first.]")
            ),
        ]
    );
    let followup: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert!(followup["messages"].as_array().unwrap().iter().any(|msg| {
        msg["role"] == "tool"
            && msg["content"]
                .as_str()
                .is_some_and(|text| text.contains("denied"))
    }));
    assert!(!root.path.join("outside.txt").exists());
}

#[test]
fn lanes_reject_before_catalog_or_session_start() {
    let root = TempRoot::new("lane-provider");
    let server = MockHttp::start(vec![]);
    for lane in ["goal", "autopilot"] {
        let out = host::command(&root, &server, &["-provider", "opencode", lane, "run", "x"])
            .env("TEST_TTY", "1")
            .env("OPENCODE_API_KEY", "fixture")
            .env("DEEPSEEK_API_KEY", "fixture")
            .env("SEEK_OPENCODE_CATALOG", "1")
            .env("TEST_CATALOG", format!("http://{}/models", server.addr))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(&format!("{lane} requires")),
            "{out:?}"
        );
        let out = host::command(&root, &server, &[lane])
            .env("TEST_TTY", "1")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("API key"),
            "{out:?}"
        );
    }
    assert!(!root.path.join("sessions").exists());
    assert!(server.requests.lock().unwrap().is_empty());
    for args in [vec!["goal", "-h"], vec!["-version", "autopilot"]] {
        let out = isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success() && out.stderr.is_empty() && !out.stdout.is_empty(),
            "{out:?}"
        );
    }
}

#[test]
fn goal_persists_only_worker_turns() {
    let root = TempRoot::new("goal-save");
    let store = Store::at(root.path.join("sessions")).unwrap();
    let cwd = root.project_canonical("cwd");
    let session = Session::new("prior-model", cwd.to_str().unwrap(), "", false, false).unwrap();
    let id = session.id.clone();
    drop(store.create(session).unwrap());
    for (turn, model) in [(1, "prior-model"), (2, "explicit-model")] {
        let path = root.path.join("sessions").join(format!("{id}.jsonl"));
        let server = MockHttp::start_with(move |request| {
            let req: Value = serde_json::from_str(&request.body).unwrap();
            if req["stream"] == true {
                return work();
            }
            // The report must never be needed to repair temporary permissions.
            let header = fs::read_to_string(&path).unwrap();
            let persisted: Value = serde_json::from_str(header.lines().next().unwrap()).unwrap();
            let valid = persisted["yolo"] != true && persisted["turns"] == turn;
            chat(json!({"met":true,"reason":if valid {"ready"} else {"unsafe header"}}))
        });
        let notice = root.path.join(format!("notice-{turn}"));
        let mut args = vec!["-resume", &id, "-json", "-p", "ignore"];
        if turn == 2 {
            args.extend(["-model", model]);
        }
        args.extend(["goal", "run", " finish", "this", "--yolo "]);
        let mut command = host::command(&root, &server, &args);
        if turn == 2 {
            command.env("TEST_NOTIFICATION_FAIL", "1");
        }
        let out = command
            .env("TEST_TTY", "1")
            .env("DEEPSEEK_API_KEY", "fixture")
            .env("TEST_NOTIFICATION", &notice)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stdout.ends_with("goal met (met) — 1 turn(s), 7 tok\n  ready\n"),
            "{stdout} {stderr}"
        );
        assert!(
            stderr.contains("goal: turn 1 (tools 0) ✓ ready"),
            "{stderr}"
        );
        assert_eq!(
            fs::read_to_string(&notice).unwrap(),
            "goal.completed\narbitrate goal met — finish this --yolo\nmet (met) after 1 turn(s), 7 tok\nready"
        );
        let saved = store.load(&id).unwrap().session;
        assert!(!saved.yolo && saved.goal.is_empty());
        assert_eq!(saved.turns, turn);
        assert_eq!(saved.messages.len(), 2 * turn as usize);
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for req in requests.iter() {
            let body: Value = serde_json::from_str(&req.body).unwrap();
            assert_eq!(body["model"], model);
        }
    }
}

#[test]
fn goal_memory_only_preserves_all_state_roots() {
    for seeded in [false, true] {
        let root = TempRoot::new("goal-memory");
        let cwd = root.project_canonical("cwd");
        let dirs = [
            root.path.join("home"),
            root.path.join("sessions"),
            cwd.join(".arbitrate"),
            cwd.join(".seek"),
        ];
        let mut args = vec!["-no-save", "--", "goal", "run", "finish", "-h"];
        let id;
        if seeded {
            for dir in &dirs {
                fs::create_dir_all(dir).unwrap();
                fs::write(dir.join("sentinel"), "original").unwrap();
            }
            let store = Store::at(&dirs[1]).unwrap();
            let mut session =
                Session::new("resumed", cwd.to_str().unwrap(), "", false, false).unwrap();
            session.goal = "other condition".into();
            id = session.id.clone();
            drop(store.create(session).unwrap());
            args.splice(0..0, ["-resume", &id]);
        }
        fs::create_dir_all(&dirs[3]).unwrap();
        fs::write(dirs[3].join("AGENTS.md"), "MUST_NOT_BE_READ").unwrap();
        let before = dirs.each_ref().map(|path| snapshot_tree(path));
        let server = MockHttp::start(vec![work(), chat(json!({"met":true}))]);
        let out = host::command(&root, &server, &args)
            .env("DEEPSEEK_API_KEY", "fixture")
            .output()
            .unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("goal met"),
            "{out:?}"
        );
        let reqs = server.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert!(reqs[0].body.contains("finish -h") && !reqs[0].body.contains("MUST_NOT_BE_READ"));
        assert_eq!(dirs.each_ref().map(|path| snapshot_tree(path)), before);
    }
}

fn git_root() -> TempRoot {
    let root = TempRoot::new("autopilot");
    let cwd = root.project("cwd");
    for args in [
        vec!["init", "-q"],
        vec!["commit", "-qm", "base", "--allow-empty"],
    ] {
        let output = isolated_command("git")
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
        assert!(output.status.success(), "{output:?}");
    }
    root
}

#[test]
fn autopilot_runs_eight_children() {
    let root = git_root();
    // The real Fleet selects general-purpose, whose template explicitly asks for wakeup.
    let paths = arbitrate_core::paths::Paths::from_root(root.path.join("home"));
    fs::create_dir_all(paths.user_agents()).unwrap();
    fs::write(
        paths.user_agents().join("general-purpose.md"),
        "---\ndescription: Fleet fixture\ntools: [read, schedule_wakeup]\n---\nFleet fixture role\n",
    )
    .unwrap();

    let barrier = Arc::new((Mutex::new((0, false)), Condvar::new()));
    let children = barrier.clone();
    let server = MockHttp::start_with(move |request| {
        let req: Value = serde_json::from_str(&request.body).unwrap();
        if req["stream"] != true {
            return chat(Value::Array(
                (1..=9)
                    .map(|i| json!({"title":format!("item {i}"),"prompt":format!("work on {i}")}))
                    .collect(),
            ));
        }
        let mut state = children.0.lock().unwrap();
        state.0 += 1;
        children.1.notify_all();
        let (mut state, timed) = children
            .1
            .wait_timeout_while(state, Duration::from_secs(45), |s| s.0 < 8 && !s.1)
            .unwrap();
        if timed.timed_out() {
            state.1 = true;
            children.1.notify_all();
        }
        work()
    });
    let notice = root.path.join("notice");
    let out = host::command(
        &root,
        &server,
        &[
            "-model",
            "deepseek-flash",
            "-tools",
            "read,schedule_wakeup",
            "autopilot",
            "run",
            "dispatch",
        ],
    )
    .env("DEEPSEEK_API_KEY", "fixture")
    .env("TEST_NOTIFICATION", &notice)
    .output()
    .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(*barrier.0.lock().unwrap(), (8, false), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let notice = fs::read_to_string(notice).unwrap();
    let report = notice
        .strip_prefix("autopilot.completed\nautopilot: 8/8 done\n")
        .unwrap();
    assert!(text.ends_with(&format!("{report}\n")), "{text}");
    assert_eq!(report.matches("✓ item ").count(), 8);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 9);
    for request in requests.iter() {
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body["model"], "deepseek-flash");
        if body["stream"] == true {
            assert!(request.body.contains("Fleet fixture role"), "{body}");
            let names = body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["function"]["name"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(names, ["read"], "{body}");
        }
    }
}

#[test]
fn autopilot_decomposition_error_and_empty_report() {
    for valid in [true, false] {
        let root = git_root();
        let server = MockHttp::start(vec![chat(if valid { json!([]) } else { json!({}) })]);
        let notice = root.path.join("notice");
        let out = host::command(&root, &server, &["autopilot", "run", "dispatch"])
            .env("DEEPSEEK_API_KEY", "fixture")
            .env("TEST_NOTIFICATION", &notice)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), valid, "{out:?}");
        assert_eq!(notice.exists(), valid);
        if valid {
            assert!(
                String::from_utf8_lossy(&out.stdout).contains("0/0 done"),
                "{out:?}"
            );
        } else {
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("arbitrate: autopilot:"),
                "{out:?}"
            );
        }
        assert_eq!(server.requests.lock().unwrap().len(), 1);
    }
}

#[test]
fn goal_guard_blocks_unattended_parent_and_worker_failure_still_reports() {
    let root = TempRoot::new("goal-guard");
    let call = json!({"choices":[{"delta":{"tool_calls":[{
        "index":0,"id":"test","type":"function",
        "function":{"name":"bash","arguments":json!({"command":"echo git push"}).to_string()}
    }]},"finish_reason":"tool_calls"}]});
    let server = MockHttp::start(vec![
        Reply::Sse {
            chunks: vec![format!("data: {call}\n\ndata: [DONE]\n\n")],
            delay_ms: 0,
        },
        Reply::Json {
            status: 400,
            body: json!({"error":{"message":"fixture worker failed"}}).to_string(),
        },
    ]);
    let notice = root.path.join("notice");
    let out = host::command(&root, &server, &["-no-save", "goal", "run", "check"])
        .env("DEEPSEEK_API_KEY", "fixture")
        .env("TEST_NOTIFICATION", &notice)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("goal stopped (error) — 1 turn(s), 0 tok"),
        "{out:?}"
    );
    assert!(
        fs::read_to_string(notice)
            .unwrap()
            .starts_with("goal.stopped\narbitrate goal stopped — check\n")
    );
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].body.contains("does not push"));
}

#[test]
fn autopilot_partial_and_total_failure_keep_report_and_exit_success() {
    for restricted in [false, true] {
        let root = git_root();
        let server = MockHttp::start_with(|req| {
            let body: Value = serde_json::from_str(&req.body).unwrap();
            if body["stream"] != true {
                return chat(json!([{"prompt":"first fixture"},{"prompt":"failure fixture"}]));
            }
            if req.body.contains("failure fixture") {
                Reply::Json {
                    status: 400,
                    body: json!({"error":{"message":"worker failed"}}).to_string(),
                }
            } else {
                work()
            }
        });
        let notice = root.path.join("notice");
        let mut args = vec!["autopilot", "run", "check"];
        if restricted {
            args.insert(0, "-plan");
        }
        let out = host::command(&root, &server, &args)
            .env("DEEPSEEK_API_KEY", "fixture")
            .env("TEST_NOTIFICATION", &notice)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let expected = if restricted {
            "autopilot.failed\nautopilot: 0/2 done"
        } else {
            "autopilot.completed\nautopilot: 1/2 done"
        };
        assert!(
            fs::read_to_string(notice).unwrap().starts_with(expected),
            "{out:?}"
        );
        assert_eq!(
            server.requests.lock().unwrap().len(),
            if restricted { 1 } else { 3 }
        );
    }
}
