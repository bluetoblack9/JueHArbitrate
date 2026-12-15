#[path = "support/host.rs"]
mod host;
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
    fs::write(&config,json!({"mcpServers":{"fixture":{"command":env!("CARGO_BIN_EXE_mcp-mock"),"args":[script]}}}).to_string()).unwrap();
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

fn no_save(provider: &str, existing: bool) {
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
    assert!(before.iter().all(|tree| tree.is_some() == existing));
    let release = Arc::new((Mutex::new(deep), Condvar::new()));
    let inference = MockHttp::start(vec![Reply::SseAfterRelease {
        release: release.clone(),
        body: DONE.into(),
    }]);
    let catalog = MockHttp::start(vec![Reply::Json {
        status: 401,
        body: "{}".into(),
    }]);
    let mut args = vec![
        "-no-save",
        "-no-suggest",
        "-json",
        "-provider",
        provider,
        "-p",
        "inspect @pic.png and @file.pdf",
    ];
    if let Some(id) = &id {
        args.extend(["-resume", id]);
    }
    let mut cmd = host::command(&root, &inference, &args);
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
    assert_eq!(catalog.requests.lock().unwrap().len(), usize::from(!deep));
    let requests = inference.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0].body;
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
        no_save("opencode", existing)
    }
}
#[test]
fn deepseek_inlines_images_without_writing_empty_or_populated_trees() {
    for existing in [false, true] {
        no_save("deepseek", existing)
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
