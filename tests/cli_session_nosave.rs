#[path = "support/host.rs"]
mod host;
#[path = "support/mcp_fixture.rs"]
mod mcp_fixture;
mod support;
use arbitrate_agent::hooksconfig::{Scope, TrustStore};
use arbitrate_core::{
    paths::{Paths, project_hooks_toml, project_mcp_json},
    types::Message,
};
use arbitrate_llm::opencatalog;
use arbitrate_state::{
    atomic::unix_now_secs,
    memory::ProjectMemory,
    session::{Session, Store},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    process::Stdio,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use support::{
    TempRoot,
    mock_http::{MockHttp, Reply},
    snapshot_tree,
};

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const DONE: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
fn data(root: &TempRoot) -> Paths {
    Paths::from_root(root.path.join("home"))
}
fn project_configs(root: &TempRoot, authorize: bool) {
    let cwd = root.project_canonical("cwd");
    let script = cwd.join("mock.json");
    fs::write(&script,json!([
 {"match_method":"initialize","respond":{"jsonrpc":"2.0","result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"stub","version":"1"}}}},
 {"match_method":"tools/list","respond":{"jsonrpc":"2.0","result":{"tools":[{"name":"raw","description":"Test data","inputSchema":{"type":"object"}}]}}}
 ]).to_string()).unwrap();
    let config = project_mcp_json(&cwd);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        json!({"mcpServers":{"fixture":{"command":mcp_fixture::mock_path(),"args":[script]}}})
            .to_string(),
    )
    .unwrap();
    let hooks = project_hooks_toml(&cwd);
    fs::write(
        &hooks,
        "[[pre_prompt_inject]]\nname='context'\ncommand='echo PRE_APPROVED_CONTEXT'\n",
    )
    .unwrap();
    if authorize {
        let trust = TrustStore::new(&data(root));
        for (scope, path) in [(Scope::Hooks, hooks), (Scope::Mcp, config)] {
            let digest = format!("{:x}", Sha256::digest(fs::read(path).unwrap()));
            trust
                .approve(scope, &cwd, &digest, unix_now_secs())
                .unwrap();
        }
    }
}
fn seed(root: &TempRoot, model: &str) -> String {
    let cwd = root.project_canonical("cwd");
    let paths = data(root);
    ProjectMemory::load_or_create(&paths, &cwd, unix_now_secs()).unwrap();
    project_configs(root, true);
    let mut snapshot = opencatalog::embedded();
    snapshot.fetched_at = Some(unix_now_secs() as u64 - 90000);
    snapshot.models[0].id = "stale-fixture".into();
    opencatalog::save_cached(&opencatalog::cache_path(&paths), &snapshot).unwrap();
    let store = Store::at(root.path.join("sessions")).unwrap();
    let session = Session::new(model, &cwd.to_string_lossy(), "", false, false).unwrap();
    let id = session.id.clone();
    let mut writer = store.create(session).unwrap();
    let make = |content: &str| Message {
        role: "user".into(),
        content: content.into(),
        ..Default::default()
    };
    writer.append_message(make("COMMITTED_PREFIX")).unwrap();
    writer.save_atomic().unwrap();
    writer.append_message(make("EXCLUDED_TAIL")).unwrap();
    id
}

fn no_save(provider: &str, existing: bool, interactive: bool) {
    let root = TempRoot::new(provider);
    let cwd = root.project_canonical("cwd");
    fs::write(cwd.join("pic.png"), STANDARD.decode(PNG).unwrap()).unwrap();
    fs::write(cwd.join("file.pdf"), b"%PDF-1.4").unwrap();
    let deep = provider == "deepseek";
    let id = existing.then(|| seed(&root, if deep { "deepseek-flash" } else { "local" }));
    let dirs = [
        root.path.join("home"),
        root.path.join("sessions"),
        cwd.join(".arbitrate"),
    ];
    let snapshot = || dirs.each_ref().map(|d| snapshot_tree(d));
    let before = snapshot();
    let legacy = cwd.join(".seek");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(
        legacy.join("config.json"),
        br#"{"default_provider":"unsupported"}"#,
    )
    .unwrap();
    fs::write(legacy.join("AGENTS.md"), "LEGACY_PROMPT_MUST_BE_IGNORED").unwrap();
    let legacy_before = snapshot_tree(&legacy);
    assert!(before.iter().all(|tree| tree.is_some() == existing));
    let release = Arc::new((Mutex::new(deep), Condvar::new()));
    let mut replies = vec![Reply::SseAfterRelease {
        release: release.clone(),
        body: DONE.into(),
    }];
    if interactive {
        replies.push(if deep {
            Reply::Json {
                status: 200,
                body: json!({"choices":[{"message":{"role":"assistant","content":"summary"}}]})
                    .to_string(),
            }
        } else {
            Reply::Sse {
                chunks: vec![DONE.into()],
                delay_ms: 0,
            }
        });
        replies.push(Reply::Sse {
            chunks: vec![DONE.into()],
            delay_ms: 0,
        });
    }
    let inference = MockHttp::start(replies);
    let catalog = MockHttp::start(vec![Reply::Json {
        status: 401,
        body: "{}".into(),
    }]);
    let mut args = vec!["-no-save", "-no-suggest", "-provider", provider];
    if !interactive {
        args.extend(["-json", "-p", "inspect @pic.png and @file.pdf"])
    }
    if let Some(id) = &id {
        args.extend(["-resume", id]);
    }
    let mut cmd = host::command(&root, &inference, &args);
    if interactive {
        cmd.env("TEST_TTY","1").env("SEEK_AUTO_SKILL_DISTILL","1")
           .env("SEEK_KEYLOG",dirs[2].join("keys.log"))
           .env("TEST_INPUT","inspect @pic.png and @file.pdf\n/branch\n/distill\n/distill --dry-run\n/checkpoints\n/compact\n/new\nafter reset\n/exit");
    }
    if cfg!(windows) || deep {
        cmd.env("TEST_HOOK_CHILD", "1");
    }
    cmd.env("OPENCODE_API_KEY", "fixture")
        .env("DEEPSEEK_API_KEY", "fixture")
        .env("SEEK_OPENCODE_CATALOG", "1")
        .env("TEST_CATALOG", format!("http://{}/models", catalog.addr));
    if existing && !deep {
        cmd.env("TEST_EXPECT_CACHED", "stale-fixture");
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !deep {
        let start = Instant::now();
        while catalog.requests.lock().unwrap().is_empty()
            && child.try_wait().unwrap().is_none()
            && start.elapsed() < Duration::from_secs(10)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(snapshot(), before);
    assert_eq!(snapshot_tree(&legacy), legacy_before);
    assert_eq!(catalog.requests.lock().unwrap().len(), usize::from(!deep));
    let requests = inference.requests.lock().unwrap();
    assert_eq!(requests.len(), if interactive { 3 } else { 1 }, "{out:?}");
    if interactive {
        assert!(requests[1].body.contains("Summarise the conversation"));
        assert!(requests[2].body.contains("after reset"));
        assert!(!requests[2].body.contains("inspect @pic.png"));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("--resume"));
    }
    let request = &requests[0].body;
    assert!(!request.contains("LEGACY_PROMPT_MUST_BE_IGNORED"));
    assert!(!request.contains("EXCLUDED_TAIL"));
    if existing {
        assert!(String::from_utf8_lossy(&out.stderr).contains("uncommitted tail"));
        for marker in ["COMMITTED_PREFIX", "PRE_APPROVED_CONTEXT", "fixture__raw"] {
            assert!(request.contains(marker), "missing {marker}: {out:?}");
        }
    }
    if deep {
        assert!(request.contains(&format!("data:image/png;base64,{PNG}")));
        assert!(request.contains("[file: file.pdf — 资产库不可用]"));
    } else {
        assert!(
            request.contains("[file: file.pdf — 文件输入需 DeepSeek 车道（--provider=deepseek）]")
        );
    }
}
#[test]
fn opencode_refreshes_without_writing_empty_or_populated_trees() {
    for existing in [false, true] {
        no_save("opencode", existing, false)
    }
}
#[test]
fn deepseek_inlines_images_without_writing_empty_or_populated_trees() {
    for existing in [false, true] {
        no_save("deepseek", existing, false)
    }
}

#[test]
fn inline_no_save_preserves_all_three_trees_through_attachments_and_switches() {
    for provider in ["deepseek", "opencode"] {
        for existing in [false, true] {
            no_save(provider, existing, true)
        }
    }
}

#[test]
fn inline_no_save_reports_unavailable_commands_without_inference() {
    let root = TempRoot::new("inline-no-save-unavailable");
    let inference = MockHttp::start(vec![]);
    for (command, notice) in [
        ("/branch", "/branch is unavailable when --no-save is active"),
        (
            "/distill",
            "writable project memory is unavailable in this session",
        ),
        (
            "/distill --dry-run",
            "writable project memory is unavailable in this session",
        ),
        ("/checkpoints", "checkpoints unavailable in this session"),
    ] {
        let output = host::command(
            &root,
            &inference,
            &["--no-save", "-no-suggest", "-provider", "deepseek"],
        )
        .env("DEEPSEEK_API_KEY", "fixture")
        .env("TEST_TTY", "1")
        .env("TEST_INPUT", format!("@scrollback\n{command}\n/exit"))
        .output()
        .unwrap();
        assert!(output.status.success(), "{command}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        // The 80-column terminal can wrap a diagnostic in the middle of a word.
        let displayed = stdout.lines().collect::<String>();
        assert!(displayed.contains(notice), "{command}: {stdout}");
        assert!(
            inference.requests.lock().unwrap().is_empty(),
            "{command} submitted a model request"
        );
    }
}

#[test]
fn project_trust_is_separate_per_domain_and_requires_interactive_text() {
    for (answers, terminal, extra, hooks, mcp) in [
        ("y\nn\n", true, "", true, false),
        ("n\nYES\n", true, "", false, true),
        ("", true, "", false, false),
        ("y\ny\n", false, "", false, false),
        ("y\ny\n", true, "-json", false, false),
        ("y\ny\n", true, "-no-save", false, false),
    ] {
        let root = TempRoot::new("trust");
        project_configs(&root, false);
        let paths = data(&root);
        let user = paths.user_hooks_toml();
        fs::create_dir_all(user.parent().unwrap()).unwrap();
        fs::write(
            user,
            "[[pre_prompt_inject]]\nname='user'\ncommand='echo INDEPENDENT_USER'\n",
        )
        .unwrap();
        let server = MockHttp::start(vec![Reply::Sse {
            chunks: vec![DONE.into()],
            delay_ms: 0,
        }]);
        let mut args = vec!["-provider", "openai", "-p", "hello"];
        if !extra.is_empty() {
            args.push(extra)
        }
        let mut cmd = host::command(&root, &server, &args);
        if cfg!(windows) || hooks {
            cmd.env("TEST_HOOK_CHILD", "1");
        }
        if terminal {
            cmd.env("TEST_TTY", "1");
        }
        let mut child = cmd
            .env("OPENAI_API_KEY", "fixture")
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(answers.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.matches("Trust this configuration?").count(),
            if terminal && extra.is_empty() { 2 } else { 0 },
            "{stderr}"
        );
        let requests = server.requests.lock().unwrap();
        let body = &requests[0].body;
        assert!(body.contains("INDEPENDENT_USER"), "{stderr}");
        assert_eq!(body.contains("PRE_APPROVED_CONTEXT"), hooks, "{stderr}");
        assert_eq!(body.contains("fixture__raw"), mcp, "{stderr}");
    }
}

#[test]
fn catalogue_gate_distinguishes_hot_expired_disabled_and_custom_label() {
    for (age, enabled, custom, expect_fetch) in [
        (0, true, false, false),
        (8 * 86400, true, false, true),
        (90000, false, false, false),
        (90000, true, true, false),
    ] {
        let root = TempRoot::new("catalogue-gate");
        let paths = data(&root);
        let mut snapshot = opencatalog::embedded();
        snapshot.models[0].id = "cached-test-model".into();
        snapshot.fetched_at = Some(unix_now_secs() as u64 - age);
        let path = opencatalog::cache_path(&paths);
        opencatalog::save_cached(&path, &snapshot).unwrap();
        let catalog = MockHttp::start(vec![Reply::Json {
            status: 200,
            body:
                r#"{"data":[{"id":"refreshed-model","type":"chat","api":{"chat-completions":{}}}]}"#
                    .into(),
        }]);
        let release = Arc::new((Mutex::new(!expect_fetch), Condvar::new()));
        let inference = MockHttp::start(vec![Reply::SseAfterRelease {
            release: release.clone(),
            body: DONE.into(),
        }]);
        let mut args = vec!["-json", "-p", "test", "-provider"];
        if custom {
            args.extend([
                "compatible",
                "-provider-name",
                "OpenCode",
                "-base-url",
                "http://127.0.0.1:1",
                "-model",
                "local",
            ]);
        } else {
            args.push("opencode");
        }
        let mut cmd = host::command(&root, &inference, &args);
        cmd.env("OPENCODE_API_KEY", "fixture")
            .env("SEEK_OPENCODE_CATALOG", if enabled { "1" } else { "off" })
            .env("TEST_CATALOG", format!("http://{}/models", catalog.addr));
        if age == 0 {
            cmd.env("TEST_EXPECT_CACHED", "cached-test-model");
        }
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if expect_fetch {
            let start = Instant::now();
            while opencatalog::load_cached(&path) == Some(snapshot.clone())
                && start.elapsed() < Duration::from_secs(8)
                && child.try_wait().unwrap().is_none()
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            *release.0.lock().unwrap() = true;
            release.1.notify_all();
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            catalog.requests.lock().unwrap().len(),
            usize::from(expect_fetch)
        );
        let saved = opencatalog::load_cached(&path).unwrap();
        if expect_fetch {
            assert_eq!(saved.models[0].id, "refreshed-model")
        } else {
            assert_eq!(saved, snapshot)
        }
    }
}

#[test]
fn image_annotations_cannot_add_a_document_named_inside_the_image_path() {
    let root = TempRoot::new("inline-quoted-image");
    let cwd = root.project_canonical("cwd");
    fs::write(
        cwd.join("a report.pdf pic.png"),
        STANDARD.decode(PNG).unwrap(),
    )
    .unwrap();
    fs::write(cwd.join("report.pdf"), b"%PDF-1.4").unwrap();
    fs::write(cwd.join("pic.png"), b"unrelated").unwrap();
    for interactive in [true, false] {
        let server = MockHttp::start(vec![Reply::Sse {
            chunks: vec![DONE.into()],
            delay_ms: 0,
        }]);
        let prompt = r#"inspect @"a report.pdf pic.png""#;
        let mut args = vec!["-provider", "deepseek", "-no-save", "-no-suggest"];
        if !interactive {
            args.extend(["-p", prompt]);
        }
        let mut command = host::command(&root, &server, &args);
        if interactive {
            command
                .env("TEST_TTY", "1")
                .env("TEST_INPUT", format!("{prompt}\n/exit"));
        }
        let out = command.env("DEEPSEEK_API_KEY", "fixture").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let body = &requests[0].body;
        assert!(body.contains(&format!("data:image/png;base64,{PNG}")));
        assert!(
            !body.contains("[file: report.pdf"),
            "image marker was parsed as input"
        );
    }
}

#[test]
fn worktree_startup_gc_skips_no_save_and_runs_for_a_saved_session() {
    let root = TempRoot::new("worktree-startup-gc");
    let cwd = root.project_canonical("cwd");
    let paths = data(&root);
    let sessions = root.path.join("session-override");
    let controlled = [
        paths.root().to_owned(),
        sessions.clone(),
        cwd.join(".arbitrate"),
    ];
    let git = |args: &[&str]| {
        support::isolated_command("git")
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
            .unwrap()
    };
    let old = "refs/arbitrate/discarded/20000101-000000-0000000000000000";
    let legacy = "refs/seek/discarded/20000101-000000-0000000000000000";
    for args in [
        &["init", "-b", "main"][..],
        &["commit", "--allow-empty", "-m", "initial"],
        &["update-ref", old, "HEAD"],
        &["update-ref", legacy, "HEAD"],
    ] {
        let result = git(args);
        assert!(result.status.success(), "{args:?}: {result:?}");
    }
    let run = |save: bool| {
        let inference = MockHttp::start(vec![Reply::Sse {
            chunks: vec![DONE.to_owned()],
            delay_ms: 0,
        }]);
        let mut command = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
        command
            .env("SEEK_HOME", paths.root())
            .env("SEEK_SESSIONS_DIR", &sessions)
            .current_dir(&cwd)
            .args([
                "-provider",
                "compatible",
                "-base-url",
                &format!("http://{}/chat", inference.addr),
                "-model",
                "local",
                "-no-suggest",
                "-p",
                "startup",
                "-json",
            ]);
        if !save {
            command.arg("--no-save");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !save {
            assert!(stderr.is_empty(), "{output:?}");
        } else {
            assert!(
                stderr.contains("20000101-000001-123456") && stderr.contains("dirty"),
                "{output:?}"
            );
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                serde_json::from_str::<serde_json::Value>(line)
                    .unwrap_or_else(|e| panic!("invalid NDJSON line {line:?}: {e}"));
            }
        }
        assert_eq!(inference.requests.lock().unwrap().len(), 1);
    };
    let exists = |name: &str| {
        git(&["show-ref", "--verify", "--quiet", name])
            .status
            .success()
    };

    // Both absent and preexisting controlled directories must survive the run unchanged.
    assert_eq!(
        controlled.each_ref().map(|path| snapshot_tree(path)),
        [None, None, None]
    );
    run(false);
    assert!(exists(old));
    assert_eq!(
        controlled.each_ref().map(|path| snapshot_tree(path)),
        [None, None, None]
    );
    for path in &controlled {
        fs::create_dir_all(path).unwrap();
        fs::write(path.join("sentinel"), b"existing data").unwrap();
    }
    // Seed an expired clean orphan worktree and a dirty worktree decoy under the project root.
    let wt_root = paths.project_worktrees(&cwd);
    let mgmt = wt_root.join(".management");
    fs::create_dir_all(&mgmt).unwrap();
    let head = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout)
        .unwrap()
        .trim()
        .to_owned();
    let common = arbitrate_core::paths::canonical_project_root(&std::path::PathBuf::from(
        String::from_utf8(git(&["rev-parse", "--path-format=absolute", "--git-common-dir"]).stdout)
            .unwrap()
            .trim(),
    ))
    .unwrap();
    let clean_id = "20000101-000000-abcdef";
    let dirty_id = "20000101-000001-123456";
    let clean_path = wt_root.join(clean_id);
    let dirty_path = wt_root.join(dirty_id);
    let clean_branch = format!("arbitrate/wt/{clean_id}");
    let dirty_branch = format!("arbitrate/wt/{dirty_id}");
    let clean_pin = format!("refs/arbitrate/worktrees/{clean_id}");
    let dirty_pin = format!("refs/arbitrate/worktrees/{dirty_id}");
    for (id, path, branch, pin) in [
        (clean_id, &clean_path, &clean_branch, &clean_pin),
        (dirty_id, &dirty_path, &dirty_branch, &dirty_pin),
    ] {
        let added = git(&[
            "worktree",
            "add",
            "-b",
            branch,
            path.to_str().unwrap(),
            &head,
        ]);
        assert!(added.status.success(), "{added:?}");
        assert!(git(&["update-ref", pin, &head]).status.success());
        let record = arbitrate_state::worktree::Record {
            schema_version: 1,
            id: id.to_owned(),
            project: cwd.clone(),
            common: common.clone(),
            branch: branch.clone(),
            automatic: true,
            base: head.clone(),
            pinned: true,
            exiting: false,
        };
        let lease = arbitrate_state::worktree::Lease::acquire(&mgmt, id, true)
            .unwrap()
            .expect("orphan decoy lease");
        lease.save(&record).unwrap();
    }
    fs::write(dirty_path.join("uncommitted.txt"), b"keep me").unwrap();

    let clean_branch_ref = format!("refs/heads/{clean_branch}");
    let dirty_branch_ref = format!("refs/heads/{dirty_branch}");
    let before = controlled.each_ref().map(|path| snapshot_tree(path));
    run(false);
    assert!(exists(old));
    assert!(exists(&clean_pin));
    assert!(exists(&clean_branch_ref));
    assert!(clean_path.is_dir());
    assert!(dirty_path.is_dir());
    assert_eq!(
        controlled.each_ref().map(|path| snapshot_tree(path)),
        before
    );

    run(true);
    assert!(!exists(old));
    assert!(exists(legacy));
    assert!(!clean_path.exists());
    assert!(!exists(&clean_pin));
    assert!(!exists(&clean_branch_ref));
    assert!(!mgmt.join(format!("{clean_id}.json")).exists());
    assert!(dirty_path.is_dir());
    assert!(exists(&dirty_pin));
    assert!(exists(&dirty_branch_ref));
}

#[cfg(unix)]
#[test]
fn worktree_startup_gc_deadline_cancels_git_and_continues_to_inference() {
    use std::os::unix::fs::PermissionsExt;

    let root = TempRoot::new("worktree-startup-gc-deadline");
    let bin = root.project("bin");
    let git = bin.join("git");
    fs::write(&git, "#!/bin/sh\nexec /bin/sleep 30\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let inference = MockHttp::start(vec![Reply::Sse {
        chunks: vec![DONE.to_owned()],
        delay_ms: 0,
    }]);
    let output = host::command(
        &root,
        &inference,
        &[
            "-provider",
            "compatible",
            "-base-url",
            "http://127.0.0.1:1/chat",
            "-model",
            "local",
            "-no-suggest",
            "-p",
            "startup",
            "-json",
        ],
    )
    .env("PATH", bin)
    .env("TEST_WORKTREE_GC_MS", "80")
    .output()
    .unwrap();

    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("worktree: startup cleanup timed out")
    );
    assert_eq!(inference.requests.lock().unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn worktree_startup_gc_session_cancel_shuts_down_and_skips_inference() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let root = TempRoot::new("worktree-startup-gc-cancel");
    let cwd = root.project_canonical("cwd");
    let home = root.path.join("home");
    let sessions = root.path.join("sessions");
    let hook = project_hooks_toml(&cwd);
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    let hook_bytes =
        b"[[session_end]]\nname='shutdown-marker'\ncommand='printf finished > shutdown-marker'\n";
    fs::write(&hook, hook_bytes).unwrap();
    let digest = format!("{:x}", Sha256::digest(hook_bytes));
    TrustStore::new(&data(&root))
        .approve(Scope::Hooks, &cwd, &digest, unix_now_secs())
        .unwrap();
    let bin = root.project("bin");
    let ready = root.path.join("git-started");
    let git = bin.join("git");
    fs::write(
        &git,
        format!("#!/bin/sh\nif [ \"$1\" = --fixture-check ]; then exit 0; fi\n: > '{}'\nexec /bin/sleep 30\n", ready.display()),
    )
    .unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    // Separate the OS's first execution of a new fixture from the GC deadline.
    let check = support::isolated_command(&git)
        .arg("--fixture-check")
        .output()
        .unwrap();
    assert!(check.status.success() && !ready.exists(), "{check:?}");
    let inference = MockHttp::start(vec![Reply::Sse {
        chunks: vec![DONE.to_owned()],
        delay_ms: 0,
    }]);
    let child = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", &home)
        .env("SEEK_SESSIONS_DIR", &sessions)
        .env(
            "PATH",
            std::env::join_paths([bin.as_path(), std::path::Path::new("/bin")]).unwrap(),
        )
        .current_dir(&cwd)
        .args([
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/chat", inference.addr),
            "-model",
            "local",
            "-no-suggest",
            "-p",
            "startup",
            "-json",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "fake git never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let kill = std::process::Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill.success());

    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("session start cancelled"),
        "{output:?}"
    );
    assert!(inference.requests.lock().unwrap().is_empty());

    // The hook distinguishes runtime shutdown from process exit alone.
    assert_eq!(fs::read(cwd.join("shutdown-marker")).unwrap(), b"finished");
    // The exited CLI must also leave a resumable session.
    let store = arbitrate_state::session::Store::at(&sessions).unwrap();
    let (sessions_list, load_errors) = store.list().unwrap();
    assert!(load_errors.is_empty(), "{load_errors:?}");
    assert_eq!(sessions_list.len(), 1);
    for meta in sessions_list {
        let resumed = store.open_for_resume(&meta.id).unwrap();
        drop(resumed);
    }
}

#[test]
fn no_save_executes_parent_tools_without_agent_and_preserves_three_trees_including_agents_and_hooks()
 {
    for populated in [false, true] {
        let root = TempRoot::new("d10-nosave-tools-agents");
        let cwd = root.project_canonical("cwd");
        let home = root.path.join("home");
        let sessions = root.path.join("sessions");
        let proj_dot = cwd.join(".arbitrate");
        fs::write(cwd.join("target.txt"), "read tool ok\n").unwrap();

        if populated {
            seed(&root, "local");
            let paths = data(&root);
            let proj_agents = proj_dot.join("agents");
            fs::create_dir_all(&proj_agents).unwrap();
            fs::write(
                proj_agents.join("reviewer.md"),
                "---\ndescription: Reviewer\ntools: [read]\n---\nReview role\n",
            )
            .unwrap();
            let user_agents = paths.user_agents();
            fs::create_dir_all(&user_agents).unwrap();
            fs::write(
                user_agents.join("helper.md"),
                "---\ndescription: User helper\ntools: [read]\n---\nUser helper role\n",
            )
            .unwrap();
            let user_hooks = paths.user_hooks_toml();
            fs::create_dir_all(user_hooks.parent().unwrap()).unwrap();
            fs::write(
                user_hooks,
                "[[pre_prompt_inject]]\nname='user'\ncommand='echo INDEPENDENT_USER'\n",
            )
            .unwrap();
            fs::write(
                home.join("config.json"),
                json!({"agents":{"explore":{"effort":"low"}}}).to_string(),
            )
            .unwrap();
            fs::create_dir_all(paths.cron_triggers()).unwrap();
            fs::write(
                paths.cron_jobs(),
                format!(
                    "{}\n",
                    json!({
                        "schema_version": 1, "name": "due", "schedule": "@every 1m",
                        "prompt": "must not fire", "created_at": 100, "next_run_at": 160,
                        "last_status": "scheduled",
                    })
                ),
            )
            .unwrap();
            fs::write(
                paths.cron_triggers().join("fixture.json"),
                json!({
                    "trigger_id": "fixture", "prompt": "must not fire",
                    "created_at": arbitrate_state::atomic::format_rfc3339_utc(unix_now_secs()),
                })
                .to_string(),
            )
            .unwrap();
        }

        let dirs = [home, sessions, proj_dot];
        let snap = || dirs.each_ref().map(|d| snapshot_tree(d));
        let before = snap();
        assert_eq!(
            before.iter().map(Option::is_some).collect::<Vec<_>>(),
            vec![populated; 3]
        );

        let tool_sse = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "read-1",
                            "type": "function",
                            "function": {"name": "read", "arguments": r#"{"path":"target.txt"}"#}
                        }]
                    },
                    "finish_reason": "tool_calls"
                }]
            })
        );
        let server = MockHttp::start(vec![
            Reply::Sse {
                chunks: vec![tool_sse],
                delay_ms: 0,
            },
            Reply::Sse {
                chunks: vec![DONE.into()],
                delay_ms: 0,
            },
        ]);

        let mut cmd = host::command(
            &root,
            &server,
            &[
                "-no-save",
                "-no-suggest",
                "-provider",
                "openai",
                "-json",
                "-p",
                "read target.txt",
            ],
        );
        cmd.env("OPENAI_API_KEY", "fixture");
        if populated {
            cmd.env("TEST_HOOK_CHILD", "1");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "populated={populated}: {out:?}");

        let stdout = String::from_utf8(out.stdout).unwrap();
        let rows: Vec<serde_json::Value> = stdout
            .lines()
            .filter(|l| l.starts_with('{'))
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(rows.iter().any(|r| r["type"] == "tool_end"), "{rows:?}");
        assert!(rows.iter().any(|r| r["type"] == "agent_end"), "{rows:?}");

        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "populated={populated}");
        let req0: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
        let tool_names: Vec<&str> = req0["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect();
        assert!(tool_names.contains(&"read"), "{tool_names:?}");
        assert!(!tool_names.contains(&"agent"), "{tool_names:?}");
        assert!(!tool_names.contains(&"schedule_wakeup"), "{tool_names:?}");
        if populated {
            assert!(tool_names.contains(&"fixture__raw"), "{tool_names:?}");
            assert!(requests[0].body.contains("PRE_APPROVED_CONTEXT"));
            assert!(requests[0].body.contains("INDEPENDENT_USER"));
        }
        assert!(
            requests[1].body.contains("read tool ok"),
            "parent read tool did not execute: {}",
            requests[1].body
        );
        assert_eq!(
            snap(),
            before,
            "D10 violation (populated={populated}): --no-save modified protected trees"
        );

        // Passing -tools agent under --no-save fails as unknown tool while keeping all 3 trees untouched.
        let rejected_server = MockHttp::start(vec![]);
        let mut rejected_cmd = host::command(
            &root,
            &rejected_server,
            &[
                "-no-save",
                "-no-suggest",
                "-provider",
                "openai",
                "-tools",
                "agent",
                "-json",
                "-p",
                "check",
            ],
        );
        rejected_cmd.env("OPENAI_API_KEY", "fixture");
        if populated {
            rejected_cmd.env("TEST_HOOK_CHILD", "1");
        }
        let rejected = rejected_cmd.output().unwrap();
        assert_eq!(rejected.status.code(), Some(2), "{rejected:?}");
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("unknown tool(s): agent"));
        assert!(rejected_server.requests.lock().unwrap().is_empty());
        assert_eq!(snap(), before);
    }
}

#[test]
fn no_save_skips_subagent_orphan_reconcile_and_notice_backfill_without_touching_index_or_locks() {
    use serde_json::Value;

    let root = TempRoot::new("d10-nosave-subagents");
    let cwd = root.project_canonical("cwd");
    let home = root.path.join("home");
    let sessions = root.path.join("sessions");
    let proj_dot = cwd.join(".arbitrate");
    let paths = data(&root);

    let proj_agents = proj_dot.join("agents");
    fs::create_dir_all(&proj_agents).unwrap();
    fs::write(
        proj_agents.join("reviewer.md"),
        "---\ndescription: Reviewer\ntools: [read]\n---\nReview role\n",
    )
    .unwrap();
    let user_agents = paths.user_agents();
    fs::create_dir_all(&user_agents).unwrap();
    fs::write(
        user_agents.join("helper.md"),
        "---\ndescription: User helper\ntools: [read]\n---\nUser helper role\n",
    )
    .unwrap();

    let index_path = paths.subagents_index(&cwd);
    let sse = |delta: Value, finish: &str| {
        let ev = json!({"choices":[{"delta":delta,"finish_reason":finish}],
            "usage":{"prompt_tokens":7,"completion_tokens":2,"total_tokens":9}});
        Reply::Sse {
            chunks: vec![format!("data: {ev}\n\ndata: [DONE]\n\n")],
            delay_ms: 0,
        }
    };

    // 1. Seed a saved session with an undelivered completed background subagent.
    let index_for_completed = index_path.clone();
    let seed_completed_srv = MockHttp::start_with(move |recorded| {
        let req: Value = serde_json::from_str(&recorded.body).unwrap();
        let has_tool = req["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool");
        let msg_str = req["messages"].to_string();
        if !has_tool && msg_str.contains("completed child work") && !msg_str.contains("seed done") {
            sse(json!({"content": "completed bg output"}), "stop")
        } else if !has_tool && msg_str.contains("seed done") {
            sse(
                json!({"tool_calls":[{
                    "index":0,
                    "id":"bg-done",
                    "type":"function",
                    "function":{
                        "name":"agent",
                        "arguments":json!({
                            "description": "completed bg",
                            "prompt": "completed child work",
                            "run_in_background": true
                        }).to_string()
                    }
                }]}),
                "tool_calls",
            )
        } else {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if let Ok(raw) = fs::read_to_string(&index_for_completed)
                    && raw
                        .lines()
                        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                        .any(|v| v["event"] == "completed")
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            sse(json!({"content": "seed parent finished"}), "stop")
        }
    });
    let out_seed = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", &home)
        .env("SEEK_SESSIONS_DIR", &sessions)
        .env("SEEK_OPENCODE_CATALOG", "0")
        .current_dir(&cwd)
        .args([
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/chat", seed_completed_srv.addr),
            "-model",
            "local",
            "-tools",
            "agent",
            "-no-suggest",
            "-json",
            "-p",
            "seed done",
        ])
        .output()
        .unwrap();
    assert!(out_seed.status.success(), "{out_seed:?}");
    let completed_rows: Vec<Value> = fs::read_to_string(&index_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(completed_rows.len(), 2, "{completed_rows:?}");
    let sid_completed = completed_rows[0]["parent_sid"].as_str().unwrap().to_owned();

    // 2. Seed an Active (orphaned) background record in subagents.jsonl by killing a second parent.
    let release_orphan = Arc::new((Mutex::new(false), Condvar::new()));
    let release_orphan_srv = release_orphan.clone();
    let seed_orphan_srv = MockHttp::start_with(move |recorded| {
        let req: Value = serde_json::from_str(&recorded.body).unwrap();
        let has_tool = req["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool");
        let msg_str = req["messages"].to_string();
        if !has_tool && msg_str.contains("seed orphan") {
            sse(
                json!({"tool_calls":[{
                    "index":0,
                    "id":"bg-orphan",
                    "type":"function",
                    "function":{
                        "name":"agent",
                        "arguments":json!({
                            "description": "orphan bg",
                            "prompt": "orphan child work",
                            "run_in_background": true
                        }).to_string()
                    }
                }]}),
                "tool_calls",
            )
        } else {
            Reply::PausedHeaders {
                release: release_orphan_srv.clone(),
            }
        }
    });
    let mut orphan_child = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", &home)
        .env("SEEK_SESSIONS_DIR", &sessions)
        .env("SEEK_OPENCODE_CATALOG", "0")
        .current_dir(&cwd)
        .args([
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/chat", seed_orphan_srv.addr),
            "-model",
            "local",
            "-tools",
            "agent",
            "-no-suggest",
            "-json",
            "-p",
            "seed orphan",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            Instant::now() < deadline,
            "orphan seed never wrote started event"
        );
        if let Ok(raw) = fs::read_to_string(&index_path)
            && raw
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .any(|v| v["event"] == "started" && v["parent_sid"] != sid_completed)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = orphan_child.kill();
    let _ = orphan_child.wait();
    *release_orphan.0.lock().unwrap() = true;
    release_orphan.1.notify_all();

    let lock_files = || -> Vec<std::path::PathBuf> {
        let mut out: Vec<_> = fs::read_dir(&sessions)
            .unwrap()
            .filter_map(|e| {
                let p = e.ok()?.path();
                (p.extension().and_then(|s| s.to_str()) == Some("lock")).then_some(p)
            })
            .collect();
        out.sort();
        out
    };
    let locks_before = lock_files();
    let index_bytes_before = fs::read(&index_path).unwrap();
    let dirs = [&home, &sessions, &proj_dot];
    let snap = || dirs.map(|d| snapshot_tree(d));
    let before = snap();

    // 3. Headless --no-save (both -resume and fresh session) must skip orphan reconcile & backfill.
    for resume_sid in [Some(sid_completed.as_str()), None] {
        let server = MockHttp::start(vec![Reply::Sse {
            chunks: vec![DONE.into()],
            delay_ms: 0,
        }]);
        let mut cmd = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
        cmd.env("SEEK_HOME", &home)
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
                "-no-save",
                "-no-suggest",
                "-json",
                "-p",
                "no save check",
            ]);
        if let Some(sid) = resume_sid {
            cmd.args(["-resume", sid]);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "resume={resume_sid:?}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("subagent:"), "{stderr}");
        let reqs = server.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        let body: Value = serde_json::from_str(&reqs[0].body).unwrap();
        let user_texts: Vec<&str> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "user")
            .filter_map(|m| m["content"].as_str())
            .collect();
        for text in &user_texts {
            for forbidden in ["<context>", "background done", "background lost"] {
                assert!(!text.contains(forbidden), "{text}");
            }
        }
        assert_eq!(fs::read(&index_path).unwrap(), index_bytes_before);
        assert_eq!(lock_files(), locks_before);
        assert_eq!(snap(), before);
    }

    // 4. Interactive --no-save -resume must also skip orphan reconcile & backfill with zero disk writes.
    let tui_server = MockHttp::start(vec![Reply::Sse {
        chunks: vec![DONE.into()],
        delay_ms: 0,
    }]);
    let tui_out = host::command(
        &root,
        &tui_server,
        &[
            "-no-save",
            "-no-suggest",
            "-provider",
            "openai",
            "-resume",
            &sid_completed,
        ],
    )
    .env("OPENAI_API_KEY", "fixture")
    .env("TEST_TTY", "1")
    .env("TEST_INPUT", "no save interactive\n/exit")
    .output()
    .unwrap();
    assert!(tui_out.status.success(), "{tui_out:?}");
    let tui_stderr = String::from_utf8_lossy(&tui_out.stderr);
    assert!(!tui_stderr.contains("subagent:"), "{tui_stderr}");
    let tui_reqs = tui_server.requests.lock().unwrap();
    assert_eq!(tui_reqs.len(), 1);
    let tui_body: Value = serde_json::from_str(&tui_reqs[0].body).unwrap();
    let tui_user_texts: Vec<&str> = tui_body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .filter_map(|m| m["content"].as_str())
        .collect();
    for text in &tui_user_texts {
        for forbidden in ["<context>", "background done", "background lost"] {
            assert!(!text.contains(forbidden), "{text}");
        }
    }
    assert_eq!(fs::read(&index_path).unwrap(), index_bytes_before);
    assert_eq!(lock_files(), locks_before);
    assert_eq!(snap(), before);
}
