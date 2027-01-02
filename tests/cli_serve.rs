#[path = "support/serve_process.rs"]
mod serve_process;
mod support;
use serve_process::bounded_output;
use std::{fs, process::Command};
use support::{TempRoot, isolated_command};

fn command(root: &TempRoot) -> Command {
    let mut cmd = isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
    cmd.env("SEEK_HOME", root.user_root()).arg("serve");
    cmd
}

#[test]
fn cli_help_is_preparsed_and_does_not_read_config() {
    let root = TempRoot::new("serve-help");
    fs::write(root.user_root().join("config.json"), "{").unwrap();
    for args in [
        &["help"][..],
        &["--frontend=web", "-h"],
        &["bad", "--help"],
        &["--bad", "-h"],
    ] {
        let out = bounded_output(command(&root).args(args));
        assert_eq!(out.status.code(), Some(0), "{args:?}: {out:?}");
        assert!(out.stderr.is_empty());
        let help = String::from_utf8(out.stdout).unwrap();
        for fragment in [
            "arbitrate serve",
            "--frontend",
            "--listen",
            "web",
            "fake",
            "voice",
            "100.64.0.0/10",
            "web.token",
            "DEEPSEEK_API_KEY",
            "max_concurrency",
        ] {
            assert!(help.contains(fragment), "{fragment}");
        }
    }
    let out = bounded_output(command(&root).arg("-help"));
    assert!(out.status.success() && out.stdout.is_empty());
    assert!(out.stderr.starts_with(b"arbitrate serve"));
    assert!(!root.user_root().join("serve").exists());
}

#[test]
fn feishu_is_not_a_production_frontend() {
    let root = TempRoot::new("serve-feishu");
    let out = bounded_output(command(&root).arg("--frontend=feishu"));
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("fake, voice, web"));
}

use arbitrate_core::paths::Paths;
use arbitrate_surfaces::controlplane::{BindingStore, ConvID, UNBOUND_HINT};
use serde_json::{Value, json};
use std::{
    net::TcpListener,
    path::PathBuf,
    process::{Child, Stdio},
    time::{Duration, Instant},
};
use support::mock_http::{MockHttp, Reply};
use tokio::time::sleep;

#[path = "support/serve_audio.rs"]
mod audio;

const WAIT: Duration = Duration::from_secs(30);

struct Process {
    child: Child,
    log: PathBuf,
    stdout: PathBuf,
}

impl Drop for Process {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        // Let the supervisor cancel and reap independent executor process groups
        // even when an assertion aborts the client mid-request.
        #[cfg(unix)]
        if serve_process::signal(&self.child.id().to_string(), "-TERM")
            && matches!(
                serve_process::wait(&mut self.child, Duration::from_secs(23)),
                Ok(Some(_))
            )
        {
            return;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Process {
    fn spawn(root: &TempRoot, cmd: &mut Command) -> Self {
        let log = root.path.join("stderr");
        let stdout = root.path.join("stdout");
        let child = cmd
            .current_dir(&root.path)
            .env("HOME", &root.path)
            .env("USERPROFILE", &root.path)
            .env("SEEK_HOME", root.user_root())
            .env("SEEK_OPENCODE_CATALOG", "0")
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout).unwrap())
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        Self { child, log, stdout }
    }

    fn log(&self) -> String {
        let bytes = fs::read(&self.log).unwrap();
        String::from_utf8_lossy(&bytes)
            .lines()
            .map(|line| line.split("?token=").next().unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn ready(&mut self, marker: &str) {
        let start = Instant::now();
        loop {
            let log = self.log();
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "early exit: {log}"
            );
            if log.contains(marker) {
                return;
            }
            assert!(start.elapsed() < WAIT, "waiting for {marker}: {log}");
            sleep(Duration::from_millis(20)).await;
        }
    }

    async fn exit(&mut self, expected: i32) -> String {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                let log = self.log();
                assert_eq!(status.code(), Some(expected), "{log}");
                assert_eq!(fs::metadata(&self.stdout).unwrap().len(), 0);
                return log;
            }
            assert!(start.elapsed() < WAIT, "did not exit: {}", self.log());
            sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    async fn stop(&mut self, signal: &str) {
        assert!(serve_process::signal(&self.child.id().to_string(), signal));
        assert!(
            self.exit(0)
                .await
                .contains("serve: plane down: drained cleanly")
        );
    }
}

#[tokio::test]
async fn usage_and_config_errors_do_not_start_web() {
    let root = TempRoot::new("serve-invalid");
    for (args, reason) in [
        (&[][..], "at least one"),
        (&["--frontend="], "empty"),
        (&["--frontend=web,voice"], "unknown"),
        (&["--frontend=voice"], "requires"),
        (&["--frontend=web", "help"], "unexpected"),
        (&["--", "-h"], "unexpected"),
        (&["--frontend"], "needs an argument"),
        (&["--listen"], "needs an argument"),
        (&["--bogus"], "not defined"),
        (&["-frontend=web", "-frontend=web"], "duplicate"),
        (
            &["-frontend=voice", "-frontend=web", "-frontend=voice"],
            "duplicate",
        ),
    ] {
        let log = Process::spawn(&root, command(&root).args(args))
            .exit(2)
            .await;
        assert_eq!(log.matches(reason).count(), 1, "{log}");
        if args == ["--bogus"] || args == ["--listen"] || args == ["--frontend"] {
            assert_eq!(log.matches("Usage:").count(), 1);
        }
    }
    for address in [
        "0.0.0.0:8790",
        "192.168.1.4:80",
        "localhost:65536",
        "127.0.0.1:bad",
    ] {
        for frontends in [&["web"][..], &["voice", "web"], &["web", "fake"], &["fake"]] {
            let mut cmd = command(&root);
            for name in frontends {
                cmd.args(["--frontend", name]);
            }
            let log = Process::spawn(&root, cmd.args(["-listen", address]))
                .exit(2)
                .await;
            assert!(!log.contains("plane up") && log.contains("web:"), "{log}");
        }
    }
    let cfg = root.user_root().join("config.json");
    for data in [
        "{",
        r#"{"schema_version":2}"#,
        r#"{"schema_version":1,"serve":{"max_concurrency":9223372036854775807}}"#,
    ] {
        fs::write(&cfg, data).unwrap();
        let log = Process::spawn(&root, command(&root).arg("--frontend=web"))
            .exit(2)
            .await;
        assert!(!log.contains("plane up"));
    }
    assert!(!root.user_root().join("serve").exists());
}

fn reserve() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").unwrap()
}

#[tokio::test]
async fn occupied_web_port_and_partial_startup() {
    let root = TempRoot::new("serve-occupied");
    let held = reserve();
    let addr = held.local_addr().unwrap().to_string();
    let config=json!({"schema_version":1,"serve":{"web_addr":addr,"projects":["a","b"],"yolo":true,"max_concurrency":7}}).to_string();
    let cfg = root.user_root().join("config.json");
    fs::write(&cfg, &config).unwrap();
    let log = Process::spawn(
        &root,
        command(&root).args(["--frontend=web", "--listen=localhost:0", "--listen="]),
    )
    .exit(2)
    .await;
    assert!(
        log.contains("frontend web down") && log.contains("all frontends stopped"),
        "{log}"
    );
    assert!(log.contains("max_parallel=7 yolo=true candidate_projects=2"));
    assert_eq!(fs::read_to_string(&cfg).unwrap(), config);
    for peer in ["fake", "voice", "voice"] {
        let mut server = Process::spawn(
            &root,
            command(&root).args(["--frontend=web", "--frontend", peer]),
        );
        server.ready("frontend web down").await;
        assert!(!server.log().contains("web: up"));
        let token = root.user_root().join("serve/web.token");
        let corrupt = fs::read_to_string(&token).unwrap() == "short";
        assert!(
            server
                .log()
                .contains(if corrupt { "token" } else { "web: listen" })
        );
        #[cfg(unix)]
        server.stop("-TERM").await;
        drop(server);
        if peer == "voice" {
            fs::write(&token, "short").unwrap();
        }
    }
}

struct Web {
    client: reqwest::Client,
    base: String,
    token: String,
}

impl Web {
    async fn start(server: &mut Process, root: &TempRoot, addr: &str) -> Self {
        server.ready(&format!("web: up: http://{addr}/")).await;
        let token = fs::read_to_string(root.user_root().join("serve/web.token")).unwrap();
        assert!(token.len() >= 16);
        Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(WAIT)
                .build()
                .unwrap(),
            base: format!("http://{addr}"),
            token,
        }
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    async fn send(&self, text: &str) {
        assert_eq!(
            self.post("/msg")
                .json(&json!({"text":text}))
                .send()
                .await
                .unwrap()
                .status(),
            202
        );
    }

    async fn events(&self) -> Events {
        let response = self
            .client
            .get(format!("{}/events", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let mut events = Events {
            response,
            buffer: Vec::new(),
        };
        assert_eq!(events.frame().await, "retry: 3000");
        events
    }

    async fn rpc(&self, method: &str, params: Value) -> Value {
        let reply = self
            .post("/rpc")
            .json(&json!({"jsonrpc":"2.0","id":7,"method":method,"params":params}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(reply["id"], 7);
        reply
    }
}

struct Events {
    response: reqwest::Response,
    buffer: Vec<u8>,
}
impl Events {
    async fn frame(&mut self) -> String {
        loop {
            if let Some(i) = self.buffer.windows(2).position(|b| b == b"\n\n") {
                let frame = self.buffer.drain(..i + 2).collect::<Vec<_>>();
                return String::from_utf8(frame).unwrap().trim_end().into();
            }
            self.buffer
                .extend_from_slice(&self.response.chunk().await.unwrap().expect("SSE closed"));
        }
    }
    async fn reply(&mut self) -> Value {
        loop {
            if let Some(data) = self.frame().await.strip_prefix("data: ") {
                return serde_json::from_str(data).unwrap();
            }
        }
    }
}

#[tokio::test]
async fn web_voice_missing_key_keeps_web_live_in_either_order() {
    for names in [["voice", "web"], ["web", "voice"]] {
        let root = TempRoot::new("serve-missing-key");
        let addr = reserve().local_addr().unwrap().to_string();
        let mut proc = Process::spawn(
            &root,
            command(&root).args([
                "--frontend",
                names[0],
                "-frontend",
                names[1],
                "--listen",
                &addr,
            ]),
        );
        let web = Web::start(&mut proc, &root, &addr).await;
        assert!(proc.log().contains(&format!(
            "frontends=[{}] max_parallel=4 yolo=false candidate_projects=0",
            names.join(",")
        )));
        let mut events = web.events().await;
        let accepted = web
            .post("/voice")
            .header("X-Seek-Device", "d")
            .header("X-Seek-Voice-Event", "v")
            .body("OggSclip")
            .send()
            .await
            .unwrap();
        assert_eq!(accepted.status(), 202);
        let frame = events.frame().await;
        assert!(
            frame.starts_with("event: voice-error") && frame.contains("DEEPSEEK_API_KEY"),
            "{frame}"
        );
        web.send("still live").await;
        assert_eq!(events.reply().await["text"], UNBOUND_HINT);
        drop(events);
        #[cfg(unix)]
        proc.stop("-INT").await;
    }
}

#[tokio::test]
async fn renamed_binary_binds_executes_and_persists_a_session() {
    let root = TempRoot::new("serve renamed");
    let renamed = root
        .path
        .join(format!("custom agent{}", std::env::consts::EXE_SUFFIX));
    fs::copy(env!("CARGO_BIN_EXE_arbitrate"), &renamed).unwrap();
    let project = root.project_canonical("mapped project");
    let legacy = root.project(".seek").join("config.json");
    fs::write(&legacy, b"legacy trap").unwrap();
    let paths = Paths::from_root(root.user_root());
    let addr = reserve().local_addr().unwrap().to_string();
    let mock=MockHttp::start(vec![Reply::Sse{chunks:vec![concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"pong\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3,\"total_tokens\":8}}\n\n",
        "data: [DONE]\n\n").into()],delay_ms:0}]);
    let cfg = paths.root().join("config.json");
    let settings = json!({"schema_version":1,"serve":{"web_addr":"0.0.0.0:1"}}).to_string();
    fs::write(&cfg, &settings).unwrap();
    let mut proc = Process::spawn(
        &root,
        isolated_command(&renamed)
            .env("PATH", root.project("empty"))
            .env("GLM_API_KEY", "fixture")
            .env(
                "GLM_BASE_URL",
                format!("http://{}/chat/completions", mock.addr),
            )
            .args([
                "serve",
                "--frontend=web",
                "--frontend=fake",
                "-listen=bad",
                "--listen",
                &addr,
            ]),
    );
    let web = Web::start(&mut proc, &root, &addr).await;
    let page = web.client.get(&web.base).send().await.unwrap();
    assert_eq!(page.status(), 200);
    assert!(page.text().await.unwrap().contains("<html"));
    assert_eq!(
        web.client
            .post(format!("{}/msg", web.base))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let mut events = web.events().await;
    web.send("hello").await;
    assert_eq!(events.reply().await["text"], UNBOUND_HINT);
    web.send(&format!("/bind {}", project.display())).await;
    assert!(
        events.reply().await["text"]
            .as_str()
            .unwrap()
            .contains("已绑定")
    );
    web.send("ping").await;
    let reply = events.reply().await;
    assert_eq!(reply["text"], "pong", "{reply} {}", proc.log());
    let store = BindingStore::open_at(paths.serve_bindings());
    let binding = store.get(&ConvID::parse("web:default").unwrap()).unwrap();
    assert!(!binding.session_id.is_empty());
    assert_eq!(binding.session_id, reply["session_id"]);
    assert_eq!(
        fs::canonicalize(binding.project_path).unwrap(),
        fs::canonicalize(project).unwrap()
    );
    drop(events);
    #[cfg(unix)]
    proc.stop("-TERM").await;
    let hits = mock.requests.lock().unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].body.contains("ping"));
    assert_eq!(fs::read_to_string(cfg).unwrap(), settings);
    assert_eq!(fs::read(legacy).unwrap(), b"legacy trap");
    assert!(!paths.serve_voice_usage().exists() && !paths.serve_voice_dir().exists());
}

fn snapshot(path: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    for entry in fs::read_dir(path).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir() {
            files.extend(snapshot(&p));
            files.insert(p, Vec::new());
        } else {
            files.insert(p.clone(), fs::read(p).unwrap());
        }
    }
    files
}

#[tokio::test]
async fn production_web_exposes_all_twelve_read_only_methods() {
    use arbitrate_state::{
        memory::{Entry, ProjectMemory},
        session::{Session, Store},
    };
    let root = TempRoot::new("serve-assets");
    let paths = Paths::from_root(root.user_root());
    let project = root.project_canonical("project");
    let memory = ProjectMemory::load_or_create(&paths, &project, 1).unwrap();
    memory
        .add(Entry::new("policy", "note", "contents"), 2)
        .unwrap();
    fs::write(
        paths.user_hooks_toml(),
        "[[session_start]]\nname = \"fixture\"\ncommand = \"echo test\"\n",
    )
    .unwrap();
    let store = Store::at(paths.sessions()).unwrap();
    store.ensure_dir().unwrap();
    let mut session = Session::new_at(
        "deepseek-chat",
        project.to_str().unwrap(),
        "",
        false,
        false,
        100,
    )
    .unwrap();
    session.committed_message_count = 2;
    let sid = &session.id;
    fs::write(
        store.dir().join(format!("{sid}.jsonl")),
        format!(
            "{}\n{}\n{}\n",
            serde_json::to_string(&session.to_header()).unwrap(),
            json!({"role":"user","content":"one"}),
            json!({"role":"assistant","content":"two"})
        ),
    )
    .unwrap();
    let addr = reserve().local_addr().unwrap().to_string();
    fs::write(
        paths.root().join("config.json"),
        json!({"schema_version":1,"serve":{"web_addr":addr}}).to_string(),
    )
    .unwrap();
    let mut proc = Process::spawn(&root, command(&root).args(["--frontend=web", "--listen="]));
    let web = Web::start(&mut proc, &root, &addr).await;
    let before = snapshot(paths.root());
    let p = json!({"sid":sid});
    assert_eq!(
        web.rpc("session/list", json!({})).await["result"]["sessions"][0]["sid"],
        *sid
    );
    assert_eq!(
        web.rpc("session/get", p.clone()).await["result"]["header"]["model"],
        "deepseek-chat"
    );
    assert_eq!(
        web.rpc("session/messages", json!({"sid":sid,"limit":1}))
            .await["result"],
        json!({"messages":[{"role":"user","content":"one"}],"next_cursor":"1"})
    );
    assert_eq!(
        web.rpc("stats/cache", p.clone()).await["result"]["hit_ratio"],
        0.0
    );
    assert!(web.rpc("stats/friction", p).await["result"]["summary"].is_object());
    for method in ["memory/projects", "project/list"] {
        assert_eq!(
            web.rpc(method, json!({})).await["result"]["projects"][0]["project_id"],
            memory.id()
        );
    }
    let id = json!({"project_id":memory.id()});
    assert_eq!(
        web.rpc("project/get", id.clone()).await["result"]["sessions"],
        1
    );
    assert_eq!(
        web.rpc("memory/list", id).await["result"]["memories"][0]["name"],
        "policy"
    );
    assert_eq!(
        web.rpc(
            "memory/get",
            json!({"project_id":memory.id(),"name":"policy"})
        )
        .await["result"]["content"],
        "contents"
    );
    assert_eq!(
        web.rpc("hooks/list", json!({})).await["result"]["hooks"][0]["name"],
        "fixture"
    );
    assert_eq!(
        web.rpc("hooks/audit/tail", json!({})).await["result"]["entries"],
        json!([])
    );
    for (method, params, code) in [
        ("session/get", json!({"sid":42}), -32602),
        ("unknown", json!({}), -32601),
        (
            "session/get",
            json!({"sid":"20260121-103045-0123456789abcdef"}),
            -32001,
        ),
    ] {
        assert_eq!(web.rpc(method, params).await["error"]["code"], code);
    }
    assert_eq!(snapshot(paths.root()), before);
    #[cfg(unix)]
    proc.stop("-TERM").await;
}
