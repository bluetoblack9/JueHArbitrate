use super::{TempDir, argv_has, block_on, read_invocations};
use crate::web_support::{BEARER, Events, events, frontend, request};
use arbitrate_core::paths::Paths;
use arbitrate_surfaces::controlplane::{
    BindingStore, BoxFuture, ConvID, EXIT_CLEAN, Executor, ExecutorConfig, Frontend, FrontendError,
    Inbound, Reply, Router, RouterConfig, ServeConfig, ServeError, StreamSender, VoiceAsr,
    VoiceFrontend, WebFrontend, exit_code, serve,
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(15);

struct Harness {
    addr: SocketAddr,
    cancel: CancelSource,
    task: JoinHandle<Result<(), ServeError>>,
    stub: TempDir,
    bindings: Arc<BindingStore>,
    _home: TempDir,
}

impl Harness {
    async fn start(
        mode: &str,
        cfg: RouterConfig,
        wrap: impl FnOnce(Arc<WebFrontend>) -> Arc<dyn Frontend>,
    ) -> Self {
        Self::start_with_voice(mode, cfg, wrap, None).await
    }

    async fn start_with_voice(
        mode: &str,
        cfg: RouterConfig,
        wrap: impl FnOnce(Arc<WebFrontend>) -> Arc<dyn Frontend>,
        asr: Option<Arc<dyn VoiceAsr>>,
    ) -> Self {
        let stub = TempDir::new("router-web-stub");
        let home = TempDir::new("router-web-home");
        let paths = Paths::from_root(home.path());
        let mut web = frontend(&paths);
        let mut ports: Vec<Arc<dyn Frontend>> = Vec::new();
        if let Some(asr) = asr {
            let mut voice = VoiceFrontend::new(asr);
            voice.attach(&mut web).unwrap();
            ports.push(Arc::new(voice));
        }
        let web = Arc::new(web);
        ports.push(wrap(web.clone()));
        let bindings = Arc::new(BindingStore::open_at(paths.serve_bindings()));
        let router = Arc::new(Router::new(
            ports.clone(),
            bindings.clone(),
            Arc::new(Executor::new(ExecutorConfig {
                binary: std::env::current_exe().unwrap(),
                timeout: Duration::from_secs(60),
                env: vec![
                    ("CP_STUB_DIR".into(), stub.path().display().to_string()),
                    ("CP_STUB_MODE".into(), mode.into()),
                ],
                ..ExecutorConfig::default()
            })),
            cfg,
        ));
        let (cancel, signal) = CancelSource::new();
        let task = tokio::spawn(serve(
            signal,
            ports,
            move |cancel, inbound| {
                let router = router.clone();
                async move { router.handle(cancel, inbound).await }
            },
            ServeConfig::default(),
        ));
        let addr = timeout(DEADLINE, web.listening_addr())
            .await
            .expect("wait for WebFrontend to listen");
        Self {
            addr,
            cancel,
            task,
            stub,
            bindings,
            _home: home,
        }
    }

    async fn post_voice(&self, device: &str, page: &str, event: &str, transcript: &str) {
        let response = request(
            self.addr,
            "POST",
            "/voice",
            &[
                ("Authorization", BEARER),
                ("X-Seek-Conversation", page),
                ("X-Seek-Device", device),
                ("X-Seek-Voice-Event", event),
            ],
            format!("OggS{transcript}").as_bytes(),
        )
        .await;
        assert_eq!(response.status, 202);
        assert_eq!(response.json(), json!({"ok":true,"event":event}));
    }

    async fn post(&self, conv: &str, text: &str) {
        let response = request(
            self.addr,
            "POST",
            "/msg",
            &[("Authorization", BEARER), ("X-Seek-Conversation", conv)],
            &serde_json::to_vec(&json!({"text": text})).unwrap(),
        )
        .await;
        assert_eq!(
            response.status, 202,
            "POST /msg {text:?}: {:?}",
            response.body
        );
        assert_eq!(response.json(), json!({"ok": true}));
    }

    async fn subscribe(&self, conv: &str) -> Events {
        events(self.addr, &format!("/events?conv={conv}")).await
    }

    async fn state(&self, conv: &str) -> Value {
        let response = request(
            self.addr,
            "GET",
            "/state",
            &[("Authorization", BEARER), ("X-Seek-Conversation", conv)],
            b"",
        )
        .await;
        assert_eq!(response.status, 200, "GET /state: {:?}", response.body);
        response.json()
    }

    async fn cmd(&self, conv: &str, stream: &mut Events, command: &str, contains: &str) -> String {
        self.post(conv, command).await;
        let body = expect_event(stream, "").await;
        let text = body["text"].as_str().unwrap();
        assert!(text.contains(contains), "{command:?}: {body}");
        assert_eq!(body, json!({"conv": format!("web:{conv}"), "text": text}));
        text.to_owned()
    }

    fn lock_child(&self) -> File {
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(self.stub.path().join("web.gate"))
            .unwrap();
        file.lock().unwrap();
        file
    }

    async fn stop(self) {
        self.cancel.cancel();
        let result = timeout(DEADLINE, self.task)
            .await
            .expect("serve must shut down with SSE clients still open")
            .unwrap();
        assert_eq!(exit_code(result.as_ref().err()), EXIT_CLEAN, "{result:?}");
    }
}

async fn expect_event(stream: &mut Events, name: &str) -> Value {
    let (actual, body) = stream.next().await;
    assert_eq!(actual, name, "SSE payload {body}");
    body
}

async fn first_delta(stream: &mut Events, text: &str) -> String {
    let body = expect_event(stream, "delta").await;
    let run = body["run"].as_str().expect("delta run");
    assert!(
        run.len() == 32
            && run
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    assert_eq!(body, json!({"run": run, "text": text}));
    run.to_owned()
}

async fn happy_tail(stream: &mut Events, conv: &str, run: &str, prompt: &str, sid: &str) {
    assert_eq!(
        expect_event(stream, "delta").await,
        json!({"run": run, "text": prompt})
    );
    assert_eq!(expect_event(stream, "usage").await["run"], run);
    assert_eq!(
        expect_event(stream, "").await,
        json!({"conv": format!("web:{conv}"), "run": run, "text": format!("Hello {prompt}"), "session_id": sid})
    );
}

pub(super) fn commands_and_resume() {
    block_on(async {
        let a = TempDir::new("router-web-a");
        let b = TempDir::new("router-web-b");
        let a_path = a.path().to_str().unwrap();
        let b_path = b.path().to_str().unwrap();
        let h = Harness::start(
            "happy",
            RouterConfig {
                projects: vec![a_path.into(), b_path.into()],
                ..RouterConfig::default()
            },
            |web| web,
        )
        .await;
        let conv = "default";
        let mut stream = events(h.addr, "/events").await;

        h.cmd(conv, &mut stream, "unbound prompt", "先发 /bind")
            .await;
        h.cmd(conv, &mut stream, "/new", "先发 /bind").await;
        let text = h.cmd(conv, &mut stream, "/projects", "当前未绑定").await;
        assert!(text.contains(a_path) && text.contains(b_path));
        h.cmd(conv, &mut stream, "/bind", "用法：/bind").await;
        assert_eq!(
            h.state(conv).await,
            json!({"bound": false, "project": "", "session": ""})
        );
        assert!(read_invocations(h.stub.path()).is_empty());

        h.cmd(conv, &mut stream, &format!("/bind {a_path}"), "已绑定项目")
            .await;
        assert_eq!(
            h.state(conv).await,
            json!({"bound": true, "project": a_path, "session": ""})
        );
        h.post(conv, "first prompt").await;
        let first = first_delta(&mut stream, "Hello ").await;
        happy_tail(&mut stream, conv, &first, "first prompt", "S1").await;
        assert_eq!(h.state(conv).await["session"], "S1");
        h.post(conv, "second prompt").await;
        let second = first_delta(&mut stream, "Hello ").await;
        happy_tail(&mut stream, conv, &second, "second prompt", "S1").await;
        assert_ne!(first, second);
        let ins = read_invocations(h.stub.path());
        assert_eq!(ins.len(), 2);
        assert!(argv_has(&ins[0], "-p", "first prompt"));
        assert!(!argv_has(&ins[0], "-resume", ""));
        assert!(argv_has(&ins[1], "-p", "second prompt"));
        assert!(argv_has(&ins[1], "-resume", "S1"));
        assert_eq!(
            std::fs::canonicalize(&ins[0].cwd).unwrap(),
            std::fs::canonicalize(a.path()).unwrap()
        );

        h.cmd(conv, &mut stream, "/projects", &format!("{a_path}  ← 当前"))
            .await;
        h.cmd(conv, &mut stream, "/new", "已开新会话").await;
        assert_eq!(
            h.state(conv).await,
            json!({"bound": true, "project": a_path, "session": ""})
        );
        h.cmd(
            conv,
            &mut stream,
            &format!("/switch {b_path}"),
            "已切换项目",
        )
        .await;
        h.cmd(conv, &mut stream, "/cancel", "当前没有正在运行的任务")
            .await;
        assert_eq!(
            h.state(conv).await,
            json!({"bound": true, "project": b_path, "session": ""})
        );
        h.stop().await;
    });
}

pub(super) fn live_multiturn() {
    block_on(async {
        let project = TempDir::new("router-web-multiturn");
        let h = Harness::start("web_multiturn", RouterConfig::default(), |web| web).await;
        let gate = h.lock_child();
        let conv = "turns";
        let mut stream = h.subscribe(conv).await;
        h.cmd(
            conv,
            &mut stream,
            &format!("/bind {}", project.path().display()),
            "已绑定项目",
        )
        .await;

        h.post(conv, "run with multiple turns").await;
        let run = first_delta(&mut stream, "Hello").await;
        // The child cannot emit turn-end or exit while this lock is held.
        drop(gate);

        for text in [" ", "world"] {
            assert_eq!(
                expect_event(&mut stream, "delta").await,
                json!({"run": run, "text": text})
            );
        }
        assert_eq!(
            expect_event(&mut stream, "tool").await,
            json!({"run": run, "id": "t1", "name": "read", "phase": "start"})
        );
        assert_eq!(
            expect_event(&mut stream, "tool").await,
            json!({"run": run, "id": "t1", "name": "read", "phase": "end", "ok": true})
        );
        expect_usage(&mut stream, &run, 100, 20, 50).await;
        assert_eq!(
            expect_event(&mut stream, "tool").await,
            json!({"run": run, "id": "t2", "name": "write", "phase": "start"})
        );
        assert_eq!(
            expect_event(&mut stream, "tool").await,
            json!({"run": run, "id": "t2", "name": "write", "phase": "end"})
        );
        assert_eq!(
            expect_event(&mut stream, "delta").await,
            json!({"run": run, "text": " again"})
        );
        expect_usage(&mut stream, &run, 20, 3, 25).await;
        assert_eq!(
            expect_event(&mut stream, "").await,
            json!({"conv": "web:turns", "run": run, "text": "Hello world again", "session_id": "SB"})
        );
        assert_eq!(h.state(conv).await["session"], "SB");
        h.stop().await;
    });
}

async fn expect_usage(
    stream: &mut Events,
    run: &str,
    prompt: i64,
    completion: i64,
    cache_hit: i64,
) {
    let body = expect_event(stream, "usage").await;
    let cost = body["cost_usd"].as_f64().expect("usage price");
    assert!(cost > 0.0, "{body}");
    assert_eq!(
        body,
        json!({"run": run, "prompt": prompt, "completion": completion, "cache_hit": cache_hit, "cost_usd": cost})
    );
}

#[derive(Default)]
struct ReplyGate {
    waiting: Notify,
    release: Notify,
}

struct GateWeb {
    web: Arc<WebFrontend>,
    first: Arc<ReplyGate>,
    second: Arc<ReplyGate>,
}

impl Frontend for GateWeb {
    fn name(&self) -> &str {
        self.web.name()
    }

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        incoming: mpsc::Sender<Inbound>,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        self.web.run(cancel, incoming)
    }

    fn send<'a>(
        &'a self,
        cancel: CancelSignal,
        conv: &'a ConvID,
        reply: Reply,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        self.web.send(cancel, conv, reply)
    }

    fn for_run(&self) -> Option<Arc<dyn Frontend>> {
        Some(Arc::new(GatedRun {
            inner: self.web.for_run().expect("WebFrontend run port"),
            first: self.first.clone(),
            second: self.second.clone(),
        }))
    }

    fn stream_sender(&self) -> Option<Arc<dyn StreamSender>> {
        self.web.stream_sender()
    }
}

struct GatedRun {
    inner: Arc<dyn Frontend>,
    first: Arc<ReplyGate>,
    second: Arc<ReplyGate>,
}

impl Frontend for GatedRun {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        incoming: mpsc::Sender<Inbound>,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        self.inner.run(cancel, incoming)
    }

    fn send<'a>(
        &'a self,
        cancel: CancelSignal,
        conv: &'a ConvID,
        reply: Reply,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            let gate = match reply.text.as_str() {
                "Hello first" => &self.first,
                "Hello second" => &self.second,
                text => panic!("unexpected gated reply {text:?}"),
            };
            gate.waiting.notify_one();
            timeout(DEADLINE, gate.release.notified())
                .await
                .expect("release gated reply");
            self.inner.send(cancel, conv, reply).await
        })
    }

    fn stream_sender(&self) -> Option<Arc<dyn StreamSender>> {
        self.inner.stream_sender()
    }
}

pub(super) fn overlapping_runs() {
    block_on(async {
        let first = Arc::new(ReplyGate::default());
        let second = Arc::new(ReplyGate::default());
        let project = TempDir::new("router-web-overlap");
        let h = Harness::start("happy", RouterConfig::default(), |web| {
            Arc::new(GateWeb {
                web,
                first: first.clone(),
                second: second.clone(),
            })
        })
        .await;
        let conv = "overlap";
        let mut stream = h.subscribe(conv).await;
        h.cmd(
            conv,
            &mut stream,
            &format!("/bind {}", project.path().display()),
            "已绑定项目",
        )
        .await;

        h.post(conv, "first").await;
        let first_run = first_delta(&mut stream, "Hello ").await;
        assert_eq!(
            expect_event(&mut stream, "delta").await,
            json!({"run": first_run, "text": "first"})
        );
        assert_eq!(expect_event(&mut stream, "usage").await["run"], first_run);
        timeout(DEADLINE, first.waiting.notified())
            .await
            .expect("first run reached final send");

        // Executor has released the per-conversation gate and Router has
        // stored S1, but the first reply has yet to consume any run metadata.
        h.post(conv, "second").await;
        let second_run = first_delta(&mut stream, "Hello ").await;
        assert_eq!(
            expect_event(&mut stream, "delta").await,
            json!({"run": second_run, "text": "second"})
        );
        assert_eq!(expect_event(&mut stream, "usage").await["run"], second_run);
        timeout(DEADLINE, second.waiting.notified())
            .await
            .expect("second run reached final send");
        assert_ne!(first_run, second_run);

        first.release.notify_one();
        assert_eq!(
            expect_event(&mut stream, "").await,
            json!({"conv": "web:overlap", "run": first_run, "text": "Hello first", "session_id": "S1"})
        );
        second.release.notify_one();
        assert_eq!(
            expect_event(&mut stream, "").await,
            json!({"conv": "web:overlap", "run": second_run, "text": "Hello second", "session_id": "S1"})
        );
        h.stop().await;
    });
}

pub(super) fn cancel_and_isolate_conversations() {
    block_on(async {
        let project = TempDir::new("router-web-cancel");
        let h = Harness::start("web_cancel", RouterConfig::default(), |web| web).await;
        let gate = h.lock_child();
        let mut left = h.subscribe("left").await;
        let mut right = h.subscribe("right").await;
        let bind = format!("/bind {}", project.path().display());
        h.cmd("left", &mut left, &bind, "已绑定项目").await;
        h.cmd("right", &mut right, &bind, "已绑定项目").await;

        h.post("left", "hold").await;
        let cancelled = first_delta(&mut left, "holding").await;
        // Left is blocked in the subprocess while the other conversation
        // executes to completion. Each wire is checked in strict frame order.
        h.post("right", "independent").await;
        let independent = first_delta(&mut right, "Hello ").await;
        happy_tail(&mut right, "right", &independent, "independent", "S2").await;
        assert_ne!(cancelled, independent);

        h.post("left", "/cancel").await;
        let mut seen_run = 0;
        for _ in 0..2 {
            let body = expect_event(&mut left, "").await;
            assert_eq!(body["conv"], "web:left");
            assert!(body["text"].as_str().unwrap().contains("已中断"), "{body}");
            assert!(body.get("session_id").is_none(), "{body}");
            if let Some(run) = body.get("run") {
                seen_run += 1;
                assert_eq!(run, &cancelled);
            }
        }
        assert_eq!(seen_run, 1, "one reply closes the live run");
        drop(gate);
        assert_eq!(h.state("left").await["session"], "");
        assert_eq!(h.state("right").await["session"], "S2");

        h.cmd("left", &mut left, "/cancel", "当前没有正在运行的任务")
            .await;
        h.cmd("right", &mut right, "/projects", "当前绑定").await;
        h.post("left", "after cancellation").await;
        let fresh = first_delta(&mut left, "Hello ").await;
        assert_ne!(fresh, cancelled);
        happy_tail(&mut left, "left", &fresh, "after cancellation", "S3").await;
        h.stop().await;
    });
}

struct FixtureAsr;

impl VoiceAsr for FixtureAsr {
    fn transcribe<'a>(
        &'a self,
        _: CancelSignal,
        audio: &'a [u8],
    ) -> BoxFuture<'a, Result<(String, i64), String>> {
        Box::pin(async move {
            let transcript = std::str::from_utf8(audio.strip_prefix(b"OggS").unwrap()).unwrap();
            Ok((transcript.to_owned(), 15))
        })
    }
}

pub(super) fn voice_reply_during_chat() {
    block_on(async {
        let chat_project = TempDir::new("router-web-chat-project");
        let voice_project = TempDir::new("router-web-voice-project");
        let h = Harness::start_with_voice(
            "web_cancel",
            RouterConfig::default(),
            |web| web,
            Some(Arc::new(FixtureAsr)),
        )
        .await;
        let gate = h.lock_child();
        let conv = "shared";
        let mut page = h.subscribe(conv).await;
        h.cmd(
            conv,
            &mut page,
            &format!("/bind {}", chat_project.path().display()),
            "已绑定项目",
        )
        .await;

        let voice_bind = format!("/bind {}", voice_project.path().display());
        h.post_voice(conv, conv, "bind", &voice_bind).await;
        assert_eq!(
            expect_event(&mut page, "voice").await,
            json!({"text":voice_bind}),
        );
        let bound = expect_event(&mut page, "").await;
        let bound_text = bound["text"].as_str().unwrap();
        assert!(bound_text.contains("已绑定项目"));
        assert_eq!(bound, json!({"conv":"web:shared","text":bound_text}));

        h.post(conv, "hold").await;
        let chat_run = first_delta(&mut page, "holding").await;
        h.post_voice(conv, conv, "prompt", "spoken words").await;
        assert_eq!(
            expect_event(&mut page, "voice").await,
            json!({"text":"spoken words"}),
        );
        assert_eq!(
            expect_event(&mut page, "").await,
            json!({"conv":"web:shared","text":"Hello spoken words"}),
        );
        drop(gate);
        assert_eq!(
            expect_event(&mut page, "delta").await,
            json!({"run":chat_run,"text":"released"}),
        );
        assert_eq!(
            expect_event(&mut page, "").await,
            json!({"conv":"web:shared","run":chat_run,"text":"holdingreleased","session_id":"not-cancelled"}),
        );
        for (conv, project, session) in [
            ("web:shared", chat_project.path(), "not-cancelled"),
            ("voice:shared", voice_project.path(), "S2"),
        ] {
            let binding = h.bindings.get(&ConvID::parse(conv).unwrap()).unwrap();
            assert_eq!(binding.session_id, session);
            assert_eq!(
                std::fs::canonicalize(binding.project_path).unwrap(),
                std::fs::canonicalize(project).unwrap(),
            );
        }
        let invocations = read_invocations(h.stub.path());
        assert_eq!(invocations.len(), 2);
        for (invocation, prompt, project) in [
            (&invocations[0], "hold", chat_project.path()),
            (&invocations[1], "spoken words", voice_project.path()),
        ] {
            assert!(argv_has(invocation, "-p", prompt));
            assert_eq!(
                std::fs::canonicalize(&invocation.cwd).unwrap(),
                std::fs::canonicalize(project).unwrap(),
            );
        }
        h.stop().await;
    });
}
