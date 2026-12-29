mod support;

use std::{
    env,
    fs::{self, File, FileTimes},
    path::{Path, PathBuf},
    process::{self, Command, Output},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, UNIX_EPOCH},
};

use arbitrate::cli::{headless::Host, run_process_with_host};
use arbitrate_core::paths::Paths;
use arbitrate_state::atomic::{format_rfc3339_utc, unix_now_secs};
use arbitrate_tools::routines::{
    flock::FileLock, notify::noop_notifier, store::Store, tick::TickOptions,
};
use serde_json::{Value, json};
use support::{
    TempRoot, isolated_command,
    mock_http::{MockHttp, Recorded, Reply},
};

const CHILD: &str = "ARBITRATE_TEST_CRON_PROCESS";
const ENDPOINT: &str = "ARBITRATE_TEST_CRON_MODEL";
const CLOCK: &str = "ARBITRATE_TEST_CRON_CLOCK";

fn main() {
    #[cfg(unix)]
    if let Some(address) = env::args()
        .nth(1)
        .and_then(|arg| arg.strip_prefix("--bash-fixture=").map(str::to_owned))
    {
        use std::{io::Read, net::TcpStream};

        let mut connection = TcpStream::connect(address).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(40)))
            .unwrap();
        // Stay alive until the scheduler reaps this process or the test closes the connection.
        let _ = connection.read(&mut [0]);
        return;
    }
    if env::var_os(CHILD).is_some() {
        let clock = env::var(CLOCK).unwrap().parse::<i64>().unwrap();
        let wall = UNIX_EPOCH + Duration::from_secs(clock.try_into().unwrap());
        process::exit(run_process_with_host(
            Host {
                endpoint: Some(env::var(ENDPOINT).unwrap().parse().unwrap()),
                ..Host::default()
            },
            Some(TickOptions {
                clock: Some(Arc::new(move || (clock, wall))),
                notifier: Some(noop_notifier()),
                ..TickOptions::default()
            }),
        ));
    }

    let control: Vec<_> = env::args().skip(1).collect();
    if control.iter().any(|arg| arg == "--list") {
        println!("cron_process: test");
        return;
    }
    for arg in control {
        assert!(
            matches!(arg.as_str(), "-q" | "--quiet" | "--nocapture")
                || arg.starts_with("--test-threads="),
            "unsupported cron_process harness argument {arg:?}"
        );
    }

    ordinary_jobs();
    startup_tick();
    startup_shutdown();
    startup_gates_and_failures();
    goal_reports();
    autopilot_reports();
    model_wakeup();
    external_triggers();
    scheduler_timeout();
    #[cfg(unix)]
    {
        process_cancellation();
        foreground_bash_stops_with_scheduled_child("canceled");
        foreground_bash_stops_with_scheduled_child("timeout");
    }
}

struct Fixture {
    root: TempRoot,
    project: PathBuf,
    paths: Paths,
    model: MockHttp,
    push: MockHttp,
    clock: i64,
}

impl Fixture {
    fn new(tag: &str, responder: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) -> Self {
        Self::with_push(tag, responder, |_| reply(200, json!({})))
    }

    fn with_push(
        tag: &str,
        responder: impl Fn(&Recorded) -> Reply + Send + Sync + 'static,
        push_responder: impl Fn(&Recorded) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let root = TempRoot::new(tag);
        root.user_root();
        let project = root.project_canonical("project with spaces");
        let paths = Paths::from_root(root.path.join("home"));
        let model = MockHttp::start_with(responder);
        let push = MockHttp::start_with(push_responder);
        fs::create_dir_all(paths.root()).unwrap();
        fs::write(
            paths.root().join("config.json"),
            json!({
                "schema_version": 1,
                "push_webhooks": [
                    { "url": format!("http://{}/all", push.addr) },
                    { "url": format!("http://{}/work", push.addr),
                      "events": ["goal.completed", "goal.stopped", "autopilot.completed", "autopilot.failed"] },
                    { "url": format!("http://{}/scheduler", push.addr),
                      "events": ["cron.completed", "cron.failed", "cron.killed", "trigger.completed", "trigger.failed", "trigger.killed"] },
                    { "url": format!("http://{}/unmatched", push.addr), "events": ["unused.fixture"] }
                ]
            })
            .to_string(),
        )
        .unwrap();
        Self {
            root,
            project,
            paths,
            model,
            push,
            clock: unix_now_secs(),
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = isolated_command(env::current_exe().unwrap());
        cmd.current_dir(&self.project)
            .env("HOME", self.root.path.join("user"))
            .env("USERPROFILE", self.root.path.join("user"))
            .env("XDG_CONFIG_HOME", self.root.path.join("user"))
            .env("SEEK_HOME", self.paths.root())
            .env("SEEK_SESSIONS_DIR", self.root.path.join("sessions"))
            .env("SEEK_OPENCODE_CATALOG", "0")
            .env("DEEPSEEK_API_KEY", "from-parent")
            .env(CHILD, "1")
            .env(ENDPOINT, format!("http://{}", self.model.addr))
            .env(CLOCK, self.clock.to_string())
            .args(args);
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn create(&self, name: &str, prompt: &str, flags: &[&str]) {
        let mut command = self.command(&["cron", "create", "--name", name, "--at", "@every 1m"]);
        let out = command
            .args(["--notify", "never", "--cwd"])
            .arg(&self.project)
            .args(flags)
            .args(["--", prompt])
            .output()
            .unwrap();
        assert!(ok(&out).contains("registered cron job"), "{out:?}");
    }

    fn store(&self) -> Store {
        Store::new(self.paths.cron_jobs())
    }

    fn history(&self, name: &str) -> Vec<Vec<Value>> {
        let mut records: Vec<_> = fs::read_dir(self.paths.cron_runs())
            .into_iter()
            .flatten()
            .map(Result::unwrap)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
            .filter_map(|entry| {
                let history: Vec<Value> = fs::read_to_string(entry.path())
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                (history[0]["job_name"] == name).then_some(history)
            })
            .collect();
        records.sort_unstable_by_key(|history| history[0]["started_at"].as_i64().unwrap());
        records
    }

    fn push_events(&self, path: &str) -> Vec<String> {
        self.push
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.path == path)
            .map(|request| body(request)["event"].as_str().unwrap().to_owned())
            .collect()
    }

    fn git(&self, args: &[&str]) -> String {
        let output = isolated_command("git")
            .current_dir(&self.project)
            .env("HOME", self.root.path.join("user"))
            .env("USERPROFILE", self.root.path.join("user"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .args([
                "-c",
                "user.name=Cron fixture",
                "-c",
                "user.email=cron@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        ok(&output).into()
    }

    fn init_git(&self) {
        self.git(&["init", "-q"]);
        self.git(&["commit", "-qm", "fixture", "--allow-empty"]);
    }
}

fn body(request: &Recorded) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

fn reply(status: u16, body: Value) -> Reply {
    Reply::Json {
        status,
        body: body.to_string(),
    }
}

fn chat(content: Value) -> Reply {
    reply(
        200,
        json!({
            "choices": [{
                "message": { "role": "assistant", "content": content.to_string() },
                "finish_reason": "stop"
            }]
        }),
    )
}

fn sse(message: Value) -> Reply {
    Reply::Sse {
        chunks: vec![format!("data: {message}\n\ndata: [DONE]\n\n")],
        delay_ms: 0,
    }
}

fn work() -> Reply {
    sse(json!({
        "choices": [{ "delta": { "content": "fixture work done" }, "finish_reason": "stop" }],
        "usage": { "prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7 }
    }))
}

fn ok(output: &Output) -> &str {
    assert!(
        output.status.success(),
        "status={}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    std::str::from_utf8(&output.stdout).unwrap()
}

fn assert_argv(history: &[Value], args: &[&str], status: &str) {
    let argv = history[0]["command"].as_array().unwrap();
    assert_eq!(&argv[1..], args, "header={}", history[0]);
    assert_eq!(history.last().unwrap()["event"], status, "{history:?}");
}

fn ordinary_jobs() {
    let mut f = Fixture::new("cron-ordinary", |_| work());
    fs::write(f.project.join("AGENTS.md"), "CWD_CONTEXT_MARKER").unwrap();
    let prompt = "-前导 中文 multi word";
    let env_key = if cfg!(windows) {
        "deepseek_api_key"
    } else {
        "DEEPSEEK_API_KEY"
    };
    f.create("plain", prompt, &["--no-yolo"]);
    fs::write(f.paths.cron_env(), format!("{env_key}='from-overlay'\n")).unwrap();
    let listed = f.run(&["cron", "list", "--json"]);
    assert_eq!(
        serde_json::from_str::<Value>(ok(&listed)).unwrap()[0]["prompt"],
        prompt
    );
    let manual = f.run(&["cron", "run", "plain"]);
    let report = ok(&manual);
    assert!(report.contains("status: completed"), "{manual:?}");
    let id = f.store().get("plain").unwrap().last_run_id;
    assert!(report.contains(&id));
    let runs = f.history("plain");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0][0]["run_id"], id);
    assert_eq!(
        runs[0][0]["project_root"],
        f.project.to_string_lossy().as_ref()
    );
    assert_argv(
        &runs[0],
        &["-p", prompt, "--no-save", "--no-cron-tick"],
        "completed",
    );
    assert!(!f.root.path.join("sessions").exists());

    f.clock = f.store().get("plain").unwrap().next_run_at.unwrap();
    let lock = FileLock::try_lock(&f.paths.cron_runs().join("plain.lock"))
        .unwrap()
        .unwrap();
    assert!(ok(&f.run(&["cron", "run", "plain"])).contains("skipped"));
    ok(&f.run(&["cron", "tick", "--verbose"]));
    assert_eq!(f.store().get("plain").unwrap().run_count, 1);
    drop(lock);
    assert_eq!(ok(&f.run(&["cron", "tick"])), "ran 1 cron job\n");
    assert_eq!(f.store().get("plain").unwrap().run_count, 2);
    assert_eq!(f.history("plain").len(), 2);
    {
        let requests = f.model.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for request in requests.iter() {
            assert!(request.body.contains(prompt) && request.body.contains("CWD_CONTEXT_MARKER"));
            assert!(request.headers.iter().any(|(name, value)| {
                name == "authorization" && value == b"Bearer from-overlay"
            }));
        }
    }
    assert_eq!(f.push_events("/all"), ["cron.completed", "cron.completed"]);
    assert_eq!(
        f.push_events("/scheduler"),
        ["cron.completed", "cron.completed"]
    );
    assert!(f.push_events("/work").is_empty());
    assert!(f.push_events("/unmatched").is_empty());
    assert!(ok(&f.run(&["cron", "delete", "plain"])).contains("deleted"));

    for (i, prompt) in ["-h", "--help"].into_iter().enumerate() {
        let name = format!("help{i}");
        f.create(&name, prompt, &[]);
        assert!(ok(&f.run(&["cron", "run", &name])).contains("status: completed"));
        let runs = f.history(&name);
        assert_argv(
            &runs[0],
            &["-p", prompt, "--no-save", "--no-cron-tick", "--yolo"],
            "completed",
        );
        assert!(runs[0].iter().any(|line| {
            line["event"] == "stdout"
                && line["data"]
                    .as_str()
                    .is_some_and(|data| data.contains("Usage:"))
        }));
    }
    assert_eq!(f.model.requests.lock().unwrap().len(), 2);
}

fn startup_tick() {
    let delivered = Arc::new((Mutex::new(false), Condvar::new()));
    let ready = Arc::clone(&delivered);
    let mut f = Fixture::with_push(
        "cron-startup-positive",
        move |request| {
            if request.body.contains("FOREGROUND_STARTUP") {
                let (lock, wake) = &*delivered;
                let (_state, timeout) = wake
                    .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(15), |done| {
                        !*done
                    })
                    .unwrap();
                if timeout.timed_out() {
                    return reply(
                        400,
                        json!({"error":{"message":"startup tick did not deliver"}}),
                    );
                }
            }
            work()
        },
        move |request| {
            if request.path == "/all" && body(request)["event"] == "cron.completed" {
                *ready.0.lock().unwrap() = true;
                ready.1.notify_all();
            }
            reply(200, json!({}))
        },
    );
    f.create("startup", "BACKGROUND_STARTUP", &["--max-runs=1"]);
    f.clock = f.store().get("startup").unwrap().next_run_at.unwrap();
    let out = f.run(&["-p", "FOREGROUND_STARTUP"]);
    assert!(ok(&out).contains("fixture work done"), "{out:?}");
    assert!(!ok(&out).contains("ran 1 cron job"));
    let runs = f.history("startup");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].last().unwrap()["event"], "completed");
    assert!(f.store().list().unwrap().is_empty());
    assert_eq!(f.push_events("/all"), ["cron.completed"]);
    let model = f.model.requests.lock().unwrap();
    assert_eq!(model.len(), 2);
    assert!(model.iter().any(|r| r.body.contains("BACKGROUND_STARTUP")));
}

fn startup_shutdown() {
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let gate = release.clone();
    let mut f = Fixture::new("cron-startup-shutdown", move |r| {
        if r.body.contains("BACKGROUND_BLOCKED") {
            *started.0.lock().unwrap() = true;
            started.1.notify_all();
            return Reply::PausedHeaders {
                release: gate.clone(),
            };
        }
        let (_guard, timed) = started
            .1
            .wait_timeout_while(
                started.0.lock().unwrap(),
                Duration::from_secs(15),
                |ready| !*ready,
            )
            .unwrap();
        if timed.timed_out() {
            return reply(
                400,
                json!({"error":{"message":"background child never started"}}),
            );
        }
        work()
    });
    f.create("blocked", "BACKGROUND_BLOCKED", &["--max-runs=1"]);
    f.clock = f.store().get("blocked").unwrap().next_run_at.unwrap();
    let out = f.run(&["-p", "FOREGROUND_COMPLETES"]);
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert!(ok(&out).contains("fixture work done"));
    let history = f.history("blocked");
    assert_eq!(history.len(), 1);
    let terminal = history[0].last().unwrap();
    assert_eq!(terminal["event"], "killed");
    assert_eq!(terminal["reason"], "canceled");
    assert!(f.store().list().unwrap().is_empty());
    assert!(f.push_events("/all").is_empty());
    for lock in [
        f.paths.cron_dir().join("tick.lock"),
        f.paths.cron_runs().join("blocked.lock"),
    ] {
        assert!(lock.exists() && FileLock::try_lock(&lock).unwrap().is_some());
    }
}

fn startup_gates_and_failures() {
    let f = Fixture::new("cron-startup-gates", |r| {
        if body(r)["stream"] == true {
            work()
        } else if r.body.contains("DIRECT_GOAL") {
            chat(json!({"met":true,"reason":"ok","hint":""}))
        } else {
            chat(json!([]))
        }
    });
    f.init_git();
    let lock = f.paths.cron_dir().join("tick.lock");
    for args in [
        &["-version"][..],
        &["cron", "list"],
        &["autopilot", "run", "DIRECT_AUTOPILOT"],
        &["--no-cron-tick", "goal", "run", "DIRECT_GOAL"],
    ] {
        ok(&f.run(args));
        assert!(!lock.exists(), "{args:?} unexpectedly entered tick");
    }
    fs::create_dir_all(f.paths.cron_dir()).unwrap();
    fs::write(f.paths.cron_jobs(), "corrupt job table").unwrap();
    let out = f.run(&["goal", "run", "DIRECT_GOAL"]);
    assert!(ok(&out).contains("goal met"), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cron auto-tick:"),
        "{out:?}"
    );
    assert_eq!(
        fs::read_to_string(f.paths.cron_jobs()).unwrap(),
        "corrupt job table"
    );
    assert!(lock.exists() && FileLock::try_lock(&lock).unwrap().is_some());
}

fn goal_reports() {
    for (met, report, event) in [
        (true, "goal met (met)", "goal.completed"),
        (false, "goal stopped (stalled)", "goal.stopped"),
    ] {
        let mut f = Fixture::new("cron-goal", move |request| {
            if body(request)["stream"] == true {
                work()
            } else {
                chat(json!({"met":met,"reason":"fixture verdict","hint":""}))
            }
        });
        f.create("goal", "GOAL_CRON_CONDITION", &["--goal", "--no-yolo"]);
        let out = f.run(&["cron", "run", "goal"]);
        assert!(ok(&out).contains("status: completed"), "{out:?}");
        let history = f.history("goal");
        assert_argv(
            &history[0],
            &["--no-cron-tick", "goal", "run", "GOAL_CRON_CONDITION"],
            "completed",
        );
        assert!(history[0].iter().any(|line| {
            line["event"] == "stdout"
                && line["data"]
                    .as_str()
                    .is_some_and(|data| data.contains(report))
        }));
        assert_eq!(f.push_events("/all"), [event, "cron.completed"]);
        assert_eq!(f.push_events("/work"), [event]);
        assert_eq!(f.push_events("/scheduler"), ["cron.completed"]);
        let sessions = arbitrate_state::session::Store::at(f.root.path.join("sessions")).unwrap();
        let (saved, warnings) = sessions.list().unwrap();
        assert!(warnings.is_empty());
        assert_eq!(saved.len(), 1);
        let snapshot = sessions.load(&saved[0].id).unwrap().session;
        assert!(snapshot.turns > 0 && !snapshot.messages.is_empty());
        assert!(!snapshot.yolo);

        if met {
            // A due watcher would run if direct memory-only goal entered startup tick.
            f.create("no-save-sentinel", "MUST_NOT_DISPATCH", &["--max-runs=1"]);
            f.clock = f
                .store()
                .get("no-save-sentinel")
                .unwrap()
                .next_run_at
                .unwrap();
            let before = support::snapshot_tree(&f.root.path.join("sessions"));
            let out = f.run(&[
                "--no-save",
                "--resume",
                &saved[0].id,
                "goal",
                "run",
                "check resume",
            ]);
            assert!(ok(&out).contains("goal met"), "{out:?}");
            assert_eq!(
                support::snapshot_tree(&f.root.path.join("sessions")),
                before
            );
            assert_eq!(f.store().get("no-save-sentinel").unwrap().run_count, 0);
            assert!(
                f.model
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|r| { !r.body.contains("MUST_NOT_DISPATCH") })
            );
        }
    }
}

fn autopilot_reports() {
    for (case, tasks, event, report_fragment) in [
        (
            "partial",
            json!([{"prompt":"worker success marker"},{"prompt":"worker failure marker"}]),
            "autopilot.completed",
            "1/2 done",
        ),
        (
            "failed",
            json!([{"prompt":"worker failure marker"}]),
            "autopilot.failed",
            "0/1 done",
        ),
        ("zero", json!([]), "autopilot.completed", "0/0 done"),
    ] {
        let f = Fixture::new("cron-autopilot", move |request| {
            if body(request)["stream"] != true {
                return chat(tasks.clone());
            }
            if request.body.contains("worker failure marker") {
                reply(400, json!({"error":{"message":"fixture worker failed"}}))
            } else {
                work()
            }
        });
        f.init_git();
        let head = f.git(&["rev-parse", "HEAD"]);
        f.create("auto", "AUTOPILOT_CRON_GOAL", &["--autopilot", "--no-yolo"]);
        let out = f.run(&["cron", "run", "auto"]);
        assert!(ok(&out).contains("status: completed"), "{case}: {out:?}");
        let runs = f.history("auto");
        assert_argv(
            &runs[0],
            &["--no-cron-tick", "autopilot", "run", "AUTOPILOT_CRON_GOAL"],
            "completed",
        );
        assert!(
            runs[0].iter().any(|line| line["event"] == "stdout"
                && line["data"]
                    .as_str()
                    .is_some_and(|data| data.contains(report_fragment))),
            "{case}: {:?}",
            runs[0]
        );
        assert_eq!(f.push_events("/all"), [event, "cron.completed"], "{case}");
        assert_eq!(f.push_events("/work"), [event], "{case}");
        assert_eq!(f.push_events("/scheduler"), ["cron.completed"], "{case}");
        assert_eq!(f.git(&["rev-parse", "HEAD"]), head, "{case}");
        assert!(f.git(&["remote", "-v"]).is_empty(), "{case}");
        if case == "partial" {
            let worktrees = f.git(&["worktree", "list", "--porcelain"]);
            assert_eq!(
                worktrees
                    .lines()
                    .filter(|line| line.starts_with("worktree "))
                    .count(),
                3
            );
        }
    }

    for case in ["non-git", "unborn", "split"] {
        let f = Fixture::new("cron-autopilot-no-report", |_| {
            reply(400, json!({"error":{"message":"fixture split failed"}}))
        });
        match case {
            "unborn" => {
                f.git(&["init", "-q"]);
            }
            "split" => f.init_git(),
            _ => {}
        }
        f.create("preflight", "UNREPORTED_AUTOPILOT", &["--autopilot"]);
        let out = f.run(&["cron", "run", "preflight"]);
        assert!(ok(&out).contains("status: failed"), "{case}: {out:?}");
        assert_eq!(f.push_events("/all"), ["cron.failed"], "{case}");
        assert!(f.push_events("/work").is_empty(), "{case}");
        let requests = f.model.requests.lock().unwrap();
        assert_eq!(requests.len(), usize::from(case == "split"), "{case}");
    }
}

fn model_wakeup() {
    let prompt = "WAKEUP_SELF_CONTAINED_NEXT_PROCESS";
    let mut f = Fixture::new("cron-wakeup", move |request| {
        let req = body(request);
        let contains_tool_result = req["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool");
        if !request.body.contains("REQUEST_WAKEUP") || contains_tool_result {
            return work();
        }
        if !req["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "schedule_wakeup")
        {
            return reply(400, json!({"error":{"message":"wakeup tool unavailable"}}));
        }
        sse(json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "wakeup-fixture",
                        "type": "function",
                        "function": {
                            "name": "schedule_wakeup",
                            "arguments": json!({"delay_seconds":60,"prompt":prompt}).to_string(),
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
    });
    let out = f.run(&["--no-cron-tick", "--yolo", "-p", "REQUEST_WAKEUP"]);
    assert!(ok(&out).contains("fixture work done"), "{out:?}");
    let jobs = f.store().list().unwrap();
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    assert_eq!(job.max_runs, 1);
    assert_eq!(job.prompt, prompt);
    assert!(job.name.starts_with("wakeup-"));
    f.clock = job.next_run_at.unwrap();

    let lock = FileLock::try_lock(&f.paths.cron_runs().join(format!("{}.lock", job.name)))
        .unwrap()
        .unwrap();
    ok(&f.run(&["cron", "tick"]));
    assert_eq!(f.store().get(&job.name).unwrap().run_count, 0);
    drop(lock);
    assert_eq!(ok(&f.run(&["cron", "tick"])), "ran 1 cron job\n");
    assert!(f.store().list().unwrap().is_empty());
    assert!(ok(&f.run(&["cron", "tick"])).is_empty());
    let history = f.history(&job.name);
    assert_eq!(history.len(), 1);
    assert_argv(
        &history[0],
        &["-p", prompt, "--no-save", "--no-cron-tick", "--yolo"],
        "completed",
    );
    let requests = f.model.requests.lock().unwrap();
    let dispatched = requests
        .iter()
        .filter(|r| r.body.contains(prompt) && !r.body.contains("REQUEST_WAKEUP"))
        .count();
    assert_eq!(dispatched, 1);
    assert_eq!(f.push_events("/all"), ["cron.completed"]);
}

fn set_mtime(path: &Path, secs: i64) {
    let time = UNIX_EPOCH + Duration::from_secs(secs.try_into().unwrap());
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(time))
        .unwrap();
}

fn external_triggers() {
    let f = Fixture::new("cron-trigger", |_| work());
    fs::write(f.project.join("AGENTS.md"), "TRIGGER_CWD_CONTEXT").unwrap();
    let trigger_dir = f.paths.cron_triggers();
    fs::create_dir_all(&trigger_dir).unwrap();
    let prompt = "EXTERNAL_FIXTURE_TRIGGER";
    for (name, created_secs, mtime) in [
        ("deliver", f.clock - 60, f.clock - 1),
        ("expired", f.clock - 61, f.clock - 2),
        ("future", f.clock, f.clock + 1),
        ("fresh", f.clock, f.clock),
    ] {
        let path = trigger_dir.join(format!("{name}.json"));
        fs::write(
            &path,
            json!({
                "trigger_id": name,
                "prompt": prompt,
                "project_root": f.project,
                "created_at": format_rfc3339_utc(created_secs),
                "ttl_minutes": 1,
            })
            .to_string(),
        )
        .unwrap();
        set_mtime(&path, mtime);
    }
    let damaged = trigger_dir.join("00-damaged.json");
    fs::write(&damaged, "broken JSON").unwrap();
    set_mtime(&damaged, f.clock - 2);
    let runs_dir = f.paths.cron_runs();
    fs::create_dir_all(&runs_dir).unwrap();
    let old_run = runs_dir.join("old.jsonl");
    let old_lock = runs_dir.join("old.lock");
    for file in [&old_run, &old_lock] {
        fs::write(file, "").unwrap();
        set_mtime(file, f.clock - 45 * 86_400);
    }
    let out = f.run(&["cron", "tick", "--verbose"]);
    assert_eq!(ok(&out), "tick: 0 job(s) considered, none due\n");
    assert!(!trigger_dir.join("deliver.json").exists());
    assert!(!trigger_dir.join("expired.json").exists());
    assert!(trigger_dir.join("future.json").exists());
    assert!(trigger_dir.join("fresh.json").exists());
    assert!(!damaged.exists());
    assert!(trigger_dir.join(".malformed/00-damaged.json").exists());
    assert!(!old_run.exists());
    assert!(old_lock.exists());
    assert!(!f.paths.cron_jobs().exists());
    let history = f.history("trigger-deliver");
    assert_eq!(history.len(), 1);
    assert_argv(
        &history[0],
        &["-p", prompt, "--no-save", "--no-cron-tick", "--yolo"],
        "completed",
    );
    assert_eq!(f.push_events("/all"), ["trigger.completed"]);
    assert_eq!(f.push_events("/scheduler"), ["trigger.completed"]);
    let requests = f.model.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].body.contains(prompt) && requests[0].body.contains("TRIGGER_CWD_CONTEXT"));
}

fn scheduler_timeout() {
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let gate = Arc::clone(&release);
    let f = Fixture::with_push(
        "cron-timeout",
        move |_| Reply::PausedHeaders {
            release: Arc::clone(&gate),
        },
        |_| reply(503, json!({"message":"fixture push rejected"})),
    );
    f.create("timeout", "TIMEOUT_BEFORE_GOAL_REPORT", &["--goal"]);
    let out = f.run(&["cron", "run", "--timeout=4s", "timeout"]);
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert!(ok(&out).contains("status: killed"), "{out:?}");
    let job = f.store().get("timeout").unwrap();
    assert_eq!(job.run_count, 1);
    let history = f.history("timeout");
    assert_eq!(history[0].last().unwrap()["reason"], "timeout");
    assert_eq!(f.model.requests.lock().unwrap().len(), 1);
    assert_eq!(f.push_events("/all"), ["cron.killed", "cron.killed"]);
    assert_eq!(f.push_events("/scheduler"), ["cron.killed", "cron.killed"]);
    assert!(f.push_events("/work").is_empty());
}

#[cfg(unix)]
fn process_cancellation() {
    use std::{process::Stdio, sync::mpsc, time::Instant};

    let (entered, started) = mpsc::channel();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let gate = Arc::clone(&release);
    let f = Fixture::new("cron-cancel", move |_| {
        let _ = entered.send(());
        Reply::PausedHeaders {
            release: Arc::clone(&gate),
        }
    });
    f.create("cancel", "WAIT_FOR_PROCESS_CANCEL", &[]);
    let mut child = f
        .command(&["cron", "run", "cancel"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = started.recv_timeout(Duration::from_secs(15));
    if started.is_err() {
        let _ = child.kill();
    }
    let signalled = isolated_command("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    let out = child.wait_with_output().unwrap();
    assert!(
        started.is_ok() && signalled.success() && status.is_some(),
        "{out:?}"
    );
    assert!(ok(&out).contains("status: killed"), "{out:?}");
    let job = f.store().get("cancel").unwrap();
    assert_eq!(job.run_count, 1);
    let history = f.history("cancel");
    assert_eq!(history[0].last().unwrap()["reason"], "canceled");
    assert!(
        FileLock::try_lock(&f.paths.cron_runs().join("cancel.lock"))
            .unwrap()
            .is_some()
    );
}

#[cfg(unix)]
fn foreground_bash_stops_with_scheduled_child(reason: &str) {
    use std::{io::Read, net::TcpListener, process::Stdio, time::Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let program = env::current_exe().unwrap();
    let program = program.to_str().unwrap().replace('\'', "'\\''");
    // Keep bash as the foreground owner of the fixture process.
    let command = format!(
        "'{program}' --bash-fixture={}; :",
        listener.local_addr().unwrap()
    );
    let f = Fixture::new("cron-foreground-bash", move |request| {
        if body(request)["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool")
        {
            return work();
        }
        sse(json!({"choices":[{"delta":{"tool_calls":[{
            "index":0,"id":"cron-bash","type":"function",
            "function":{"name":"bash","arguments":json!({"command":command}).to_string()}
        }]},"finish_reason":"tool_calls"}]}))
    });
    f.create("shell", "Run the foreground shell fixture", &[]);
    let timeout = if reason == "timeout" { "15s" } else { "30s" };
    let mut child = f
        .command(&["cron", "run", "--timeout", timeout, "shell"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let connection = loop {
        match listener.accept() {
            Ok((connection, _)) => break Some(connection),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("shell fixture listener: {error}"),
        }
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let signalled = reason != "canceled"
        || connection.is_some()
            && isolated_command("kill")
                .args(["-TERM", &child.id().to_string()])
                .status()
                .is_ok_and(|status| status.success());
    let deadline = Instant::now() + Duration::from_secs(30);
    let settled = loop {
        if child.try_wait().unwrap().is_some() {
            break true;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let closed = connection.map(|mut stream| {
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        // Dropping the socket also releases the fixture if a regression left it running.
        matches!(stream.read(&mut [0]), Ok(0))
    });
    let out = child.wait_with_output().unwrap();
    assert!(
        settled && signalled && closed.is_some(),
        "{reason}: {out:?}"
    );
    assert!(ok(&out).contains("status: killed"), "{reason}: {out:?}");
    let history = f.history("shell");
    assert_eq!(history.len(), 1);
    let terminal = history[0].last().unwrap();
    assert_eq!(terminal["event"], "killed");
    assert_eq!(terminal["reason"], reason);
    assert_eq!(f.store().get("shell").unwrap().run_count, 1);
    assert!(
        FileLock::try_lock(&f.paths.cron_runs().join("shell.lock"))
            .unwrap()
            .is_some()
    );
    assert_eq!(closed, Some(true), "foreground bash survived cron {reason}");
}
