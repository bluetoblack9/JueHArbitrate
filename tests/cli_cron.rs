mod support;

use std::process::{Command, Output};

use serde_json::{Value, json};
use support::TempRoot;

fn command(root: &TempRoot) -> Command {
    let mut cmd = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
    cmd.current_dir(&root.path)
        .env_remove("DEEPSEEK_API_KEY")
        .env("SEEK_HOME", root.path.join("home"))
        .arg("cron");
    cmd
}

fn run(root: &TempRoot, args: &[&str]) -> Output {
    command(root).args(args).output().unwrap()
}

fn stdout(out: &Output) -> &str {
    std::str::from_utf8(&out.stdout).unwrap()
}

fn stderr(out: &Output) -> &str {
    std::str::from_utf8(&out.stderr).unwrap()
}

fn success(out: &Output) {
    assert!(out.status.success(), "{}", stderr(out));
    assert!(out.stderr.is_empty(), "{}", stderr(out));
}

#[test]
fn help_and_errors_use_the_selected_command_stream() {
    let root = TempRoot::new("cron-help");
    for args in [&[][..], &["help"], &["-h"], &["--help"]] {
        let out = run(&root, args);
        success(&out);
        assert!(stdout(&out).contains("arbitrate cron create"));
        assert!(!stdout(&out).contains("--autopilot"));
    }
    for leaf in ["create", "list", "delete", "run", "tick", "config"] {
        let out = run(&root, &[leaf, "-h"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert!(stderr(&out).contains(&format!("Usage of cron {leaf}")));
        assert!(stderr(&out).contains("arbitrate: flag: help requested"));
        if leaf == "create" {
            assert!(stderr(&out).contains("-autopilot"));
            assert!(stderr(&out).contains("-goal"));
        }
    }
    for args in [&["unknown"][..], &["config", "help"]] {
        let out = run(&root, args);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert!(stderr(&out).contains("subcommand"));
        assert!(!stderr(&out).contains("Usage"));
    }
    assert!(!root.path.join("home").exists());
}

#[test]
fn create_and_list_keep_flag_order_and_project_the_jobs() {
    let root = TempRoot::new("cron-store");
    let empty = run(&root, &["ls", "--json", "ignored"]);
    success(&empty);
    assert_eq!(stdout(&empty), "null\n");

    let out = run(
        &root,
        &[
            "create",
            "-name=old",
            "--name",
            "watch",
            "--at",
            "0 0 1 * *",
            "--goal",
            "--no-yolo",
            "--",
            "-p",
            "  hello 中  ",
        ],
    );
    success(&out);
    assert_eq!(
        stdout(&out),
        "registered cron job \"watch\" (next run: 0 0 1 * *)\n"
    );
    let out = run(&root, &["list", "--json"]);
    success(&out);
    let jobs: Value = serde_json::from_slice(&out.stdout).unwrap();
    let job = &jobs[0];
    assert_eq!(job["name"], "watch");
    assert_eq!(job["schedule"], "0 0 1 * *");
    assert_eq!(job["prompt"], "-p   hello 中");
    assert_eq!(job["goal"], true);
    assert!(job.get("yolo").is_none());
    assert!(job.get("schema_version").is_none());
    assert!(job["created_at"].as_str().unwrap().ends_with('Z'));
    assert!(job["next_run_at"].as_str().unwrap().ends_with('Z'));

    let duplicate = run(&root, &["create", "--name", "watch", "different"]);
    assert_eq!(duplicate.status.code(), Some(1));
    assert!(stderr(&duplicate).contains("already exists"));
    success(&run(
        &root,
        &[
            "create",
            "--force",
            "--name",
            "watch",
            "different",
            "--goal",
        ],
    ));
    let listing = run(&root, &["list", "ignored", "--json"]);
    success(&listing);
    assert!(stdout(&listing).contains("NAME"));
    assert!(stdout(&listing).contains("different --goal"));
    success(&run(&root, &["rm", "watch"]));
    let absent = run(&root, &["delete", "watch"]);
    assert_eq!(absent.status.code(), Some(1));
    assert!(stderr(&absent).contains("not found"));
}

#[test]
fn rejects_conflicting_flags_and_limits_before_creating_jobs() {
    let root = TempRoot::new("cron-invalid");
    for (args, diagnostic) in [
        (
            &["create", "--goal", "--autopilot"][..],
            "mutually exclusive",
        ),
        (&["create", "--at", "nope"], "<prompt> required"),
        (&["create", "--max-runs=-1", "prompt"], "max-runs"),
        (&["create", "--max-runs=4294967296", "prompt"], "max-runs"),
        (&["run", "named", "--timeout", "25ms"], "exactly one"),
        (&["run", "--timeout=invalid", "named"], "invalid"),
        (&["tick", "--timeout=25ms"], "flag provided but not defined"),
    ] {
        let out = run(&root, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty());
        assert!(stderr(&out).contains(diagnostic), "{}", stderr(&out));
    }
    assert!(!root.path.join("home/cron/jobs.jsonl").exists());
}

#[test]
fn idle_and_lock_held_tick_use_distinct_verbose_output() {
    let root = TempRoot::new("cron-tick");
    let out = run(&root, &["tick"]);
    success(&out);
    assert!(out.stdout.is_empty());
    let out = run(&root, &["tick", "--verbose", "ignored"]);
    success(&out);
    assert_eq!(stdout(&out), "tick: 0 job(s) considered, none due\n");
    let lock_path = root.path.join("home/cron/tick.lock");
    let lock = arbitrate_tools::routines::flock::FileLock::try_lock(&lock_path)
        .unwrap()
        .unwrap();
    let out = run(&root, &["tick", "--verbose"]);
    success(&out);
    assert!(stdout(&out).contains("tick.lock held by another process"));
    drop(lock);
}

#[test]
fn offline_config_check_checks_all_targets_and_redacts_urls() {
    let root = TempRoot::new("cron-config");
    let empty = run(&root, &["config"]);
    success(&empty);
    assert!(stdout(&empty).contains("no push webhooks configured"));
    let home = root.path.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        json!({
            "schema_version": 1,
            "push_webhooks": [
                { "url": "http://127.0.0.1:1/private-token?token=sensitive" },
                { "url": "file:///secret-path", "format": "unsupported" },
                { "format": "feishu", "app_secret": "secret-value" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let out = run(&root, &["config", "check", "ignored"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("✓ [0]"));
    assert!(stdout(&out).contains("✗ [1]"));
    assert!(stdout(&out).contains("✓ [2]"));
    assert!(stderr(&out).contains("1 of 3 webhook(s) failed validation"));
    for secret in ["private-token", "sensitive", "secret-path", "secret-value"] {
        assert!(!stdout(&out).contains(secret));
        assert!(!stderr(&out).contains(secret));
    }
}

#[test]
fn manual_run_reports_lock_contention_and_the_current_run_outcome() {
    let root = TempRoot::new("cron-manual");
    let cron = root.path.join("home/cron");
    success(&run(
        &root,
        &[
            "create",
            "--name=retry",
            "--max-runs=2",
            "--notify=never",
            "test",
        ],
    ));
    std::fs::write(cron.join("env"), "# credentials\n=fixture-secret").unwrap();

    let lock = arbitrate_tools::routines::flock::FileLock::try_lock(&cron.join("runs/retry.lock"))
        .unwrap()
        .unwrap();
    let skip = run(&root, &["run", "retry"]);
    success(&skip);
    assert!(stdout(&skip).contains("another run is active"));
    assert!(!stdout(&skip).contains("status:"));
    drop(lock);

    let failed = run(&root, &["run", "--timeout=0", "retry"]);
    success(&failed);
    assert!(stdout(&failed).contains("status: failed"));
    assert!(stdout(&failed).contains("error:"));
    assert!(stdout(&failed).contains("run id:"));
    let list = run(&root, &["list", "--json"]);
    success(&list);
    let jobs: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(jobs[0]["run_count"], 1);
    assert_eq!(jobs[0]["last_status"], "failed");
    assert!(jobs[0]["last_error"].as_str().unwrap().contains("env:2"));
    for output in [&failed, &list] {
        assert!(!stdout(output).contains("fixture-secret"));
        assert!(!stderr(output).contains("fixture-secret"));
    }
    assert!(
        !std::fs::read_to_string(cron.join("jobs.jsonl"))
            .unwrap()
            .contains("fixture-secret")
    );

    let deleted = run(&root, &["run", "retry"]);
    success(&deleted);
    assert!(stdout(&deleted).contains("ran and self-deleted"));
    let list = run(&root, &["list", "--json"]);
    success(&list);
    assert_eq!(stdout(&list), "null\n");
    let absent = run(&root, &["run", "retry"]);
    assert_eq!(absent.status.code(), Some(1));
    assert!(stderr(&absent).contains("not found"));
    assert!(!stdout(&absent).contains("self-deleted"));
}

#[test]
fn malformed_config_reports_location_without_echoing_values() {
    let root = TempRoot::new("cron-config-redact");
    let home = root.path.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"push_webhooks": "SECRET_TEST_INVALID_FIELD"}"#,
    )
    .unwrap();
    let out = run(&root, &["config", "check"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(stderr(&out).contains("invalid config.json"));
    assert!(!stderr(&out).contains("SECRET_TEST_INVALID_FIELD"));
}

#[test]
fn probe_posts_template_with_test_event_even_when_subscription_excludes_it() {
    use support::mock_http::{MockHttp, Reply};

    let root = TempRoot::new("cron-probe");
    let server = MockHttp::start(vec![Reply::Json {
        status: 200,
        body: "{}".into(),
    }]);
    let home = root.path.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        json!({
            "push_webhooks": [{
                "url": format!("http://{}/redacted-route", server.addr),
                "format": "template",
                "template": "{\"subject\":\"{{title}}\",\"source\":\"{{event}}\"}",
                "events": ["cron.failed"]
            }]
        })
        .to_string(),
    )
    .unwrap();
    let offline = run(&root, &["config", "check"]);
    success(&offline);
    assert!(server.requests.lock().unwrap().is_empty());

    let probe = run(&root, &["config", "--probe"]);
    success(&probe);
    assert!(stdout(&probe).contains("probe delivered"));
    assert!(!stdout(&probe).contains("redacted-route"));
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/redacted-route");
    assert_eq!(
        serde_json::from_str::<Value>(&requests[0].body).unwrap(),
        json!({ "subject": "arbitrate webhook test", "source": "test" }),
    );
}

#[test]
fn probe_sends_loopback_webhook_directly_with_http_proxy_set() {
    use support::mock_http::{MockHttp, Reply};

    let root = TempRoot::new("cron-probe-loopback");
    let reply = Reply::Json {
        status: 200,
        body: "{}".into(),
    };
    let target = MockHttp::start(vec![reply.clone()]);
    let proxy = MockHttp::start(vec![reply]);
    let home = root.path.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        json!({"push_webhooks": [{
            "url": format!("http://{}/notify?token=fixture-loopback-token", target.addr),
        }]})
        .to_string(),
    )
    .unwrap();

    let out = command(&root)
        .env("HTTP_PROXY", format!("http://{}", proxy.addr))
        .env_remove("NO_PROXY")
        .args(["config", "check", "--probe"])
        .output()
        .unwrap();
    assert!(
        proxy.requests.lock().unwrap().is_empty(),
        "the loopback webhook request reached the HTTP proxy"
    );
    success(&out);
    let requests = target.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/notify?token=fixture-loopback-token");
    assert!(!stdout(&out).contains("fixture-loopback-token"));
}

#[test]
fn probe_continues_after_invalid_feishu_and_reports_each_failure() {
    use support::mock_http::{MockHttp, Reply};
    let root = TempRoot::new("cron-probe-failures");
    let server = MockHttp::start(vec![
        Reply::Json {
            status: 503,
            body: "sensitive-response".into(),
        },
        Reply::Json {
            status: 200,
            body: "{}".into(),
        },
    ]);
    let home = root.path.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        json!({"push_webhooks":[
            {"format":"feishu", "app_secret":"sensitive-secret"},
            {"url":format!("http://{}/sensitive-first", server.addr)},
            {"url":format!("http://{}/sensitive-second", server.addr)},
        ]})
        .to_string(),
    )
    .unwrap();
    let out = run(&root, &["config", "check", "--probe"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("Feishu requires app_id"));
    assert!(stdout(&out).contains("503"));
    assert!(stdout(&out).contains("✓ [2]"));
    assert!(stderr(&out).contains("2 of 3 webhook(s) failed validation"));
    assert!(!stdout(&out).contains("sensitive") && !stderr(&out).contains("sensitive"));
    let requests = server.requests.lock().unwrap();
    assert_eq!(
        requests.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        ["/sensitive-first", "/sensitive-second"]
    );
}

#[test]
fn damaged_job_table_blocks_mutation_and_surfaces_the_store_error() {
    let root = TempRoot::new("cron-damaged");
    let dir = root.path.join("home/cron");
    std::fs::create_dir_all(&dir).unwrap();
    let jobs = dir.join("jobs.jsonl");
    let malformed = b"{invalid jobs json}\n";
    std::fs::write(&jobs, malformed).unwrap();
    for args in [
        &["list", "--json"][..],
        &["delete", "missing"],
        &["create", "prompt"],
    ] {
        let out = run(&root, args);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert!(stderr(&out).contains("corrupt jobs.jsonl line 1"));
        assert_eq!(std::fs::read(&jobs).unwrap(), malformed);
    }
}
