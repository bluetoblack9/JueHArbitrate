mod web_support;

use arbitrate_core::paths::Paths;
use arbitrate_surfaces::controlplane::{
    BoxFuture, ConvID, Frontend, Inbound, Reply, VoiceAsr, VoiceFrontend,
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use serde_json::json;
use std::sync::Arc;
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};
use web_support::{BEARER, LIMIT, Server, TempDir, events, frontend, launch, request};

type Transcript = Result<(String, i64), String>;

struct AsrCall {
    audio: Vec<u8>,
    complete: oneshot::Sender<Transcript>,
}

struct ControlledAsr(mpsc::UnboundedSender<AsrCall>);

impl VoiceAsr for ControlledAsr {
    fn transcribe<'a>(&'a self, _: CancelSignal, audio: &'a [u8]) -> BoxFuture<'a, Transcript> {
        Box::pin(async move {
            let (complete, result) = oneshot::channel();
            self.0
                .send(AsrCall {
                    audio: audio.to_vec(),
                    complete,
                })
                .ok()
                .unwrap();
            result.await.unwrap()
        })
    }
}

struct VoiceServer {
    server: Server,
    voice: Arc<VoiceFrontend>,
    cancel: CancelSource,
    task: JoinHandle<()>,
    calls: mpsc::UnboundedReceiver<AsrCall>,
    inbound: mpsc::Receiver<Inbound>,
    _root: TempDir,
}

impl VoiceServer {
    async fn new(inbound_capacity: usize) -> Self {
        let root = TempDir::new("voice");
        let mut web = frontend(&Paths::from_root(root.path()));
        let (calls_tx, calls) = mpsc::unbounded_channel();
        let mut voice = VoiceFrontend::new(Arc::new(ControlledAsr(calls_tx)));
        voice.attach(&mut web).unwrap();
        let voice = Arc::new(voice);
        let (cancel, parent) = CancelSource::new();
        let (child, cancel_signal) = parent.child();
        let (tx, inbound) = mpsc::channel(inbound_capacity);
        let running_voice = voice.clone();
        let task = tokio::spawn(async move {
            let _child = child;
            running_voice.run(cancel_signal, tx).await.unwrap();
        });
        Self {
            server: launch(web).await,
            voice,
            cancel,
            task,
            calls,
            inbound,
            _root: root,
        }
    }

    async fn upload(
        &self,
        device: &str,
        event: &str,
        page: &str,
        audio: &[u8],
    ) -> web_support::Response {
        request(
            self.server.addr,
            "POST",
            page,
            &[
                ("Authorization", BEARER),
                ("X-Seek-Device", device),
                ("X-Seek-Voice-Event", event),
            ],
            audio,
        )
        .await
    }

    async fn call(&mut self) -> AsrCall {
        timeout(LIMIT, self.calls.recv()).await.unwrap().unwrap()
    }

    async fn inbound(&mut self) -> Inbound {
        timeout(LIMIT, self.inbound.recv()).await.unwrap().unwrap()
    }

    async fn reply(&self, device: &str, text: &str) {
        self.voice
            .send(
                self.cancel.signal(),
                &ConvID::new("voice", device).unwrap(),
                Reply { text: text.into() },
            )
            .await
            .unwrap();
    }

    async fn stop(self) {
        self.cancel.cancel();
        timeout(LIMIT, self.task).await.unwrap().unwrap();
        self.server.stop().await;
    }
}

#[tokio::test]
async fn wav_upload_preserves_audio_and_transcript_for_page_and_inbound() {
    let mut host = VoiceServer::new(1).await;
    let mut page = events(host.server.addr, "/events?conv=page-1").await;
    let wav = b"RIFF\x05\0\0\0WAVE\xff";
    let accepted = host.upload("d", "e", "/voice?conv=page-1", wav).await;
    assert_eq!(accepted.status, 202);
    assert_eq!(accepted.json(), json!({"ok":true,"event":"e"}));

    let call = host.call().await;
    assert_eq!(call.audio, wav);
    let text = " 你好 ";
    call.complete.send(Ok((text.into(), 58))).unwrap();
    assert_eq!(page.next().await, ("voice".into(), json!({"text":text})));
    assert_eq!(
        host.inbound().await,
        Inbound {
            conv: ConvID::parse("voice:d").unwrap(),
            text: text.into(),
            sender: "d".into(),
            event_id: "e".into(),
            direct_at: true,
        }
    );
    host.reply("d", "reply").await;
    assert_eq!(
        page.next().await,
        ("".into(), json!({"conv":"web:page-1","text":"reply"}))
    );
    host.stop().await;
}

const OGG: &[u8] = b"OggS\xff";

#[tokio::test]
async fn absent_duplicate_shared_and_late_mounts_fail_explicitly() {
    let root = TempDir::new("voice-mount");
    let paths = Paths::from_root(root.path());
    let (calls, _rx) = mpsc::unbounded_channel();
    let asr = Arc::new(ControlledAsr(calls));
    let mut voice = VoiceFrontend::new(asr.clone());
    let (_source, cancel) = CancelSource::new();
    let mut web = frontend(&paths);
    let shared = web.for_run().unwrap();
    assert!(voice.attach(&mut web).is_err());
    drop(shared);

    let (inbound, _) = mpsc::channel(1);
    let result = timeout(LIMIT, voice.run(cancel.clone(), inbound))
        .await
        .unwrap();
    assert!(result.unwrap_err().0.contains("web frontend"));

    let (cancel_web, web_signal) = CancelSource::new();
    let (inbound, _) = mpsc::channel(1);
    cancel_web.cancel();
    timeout(LIMIT, web.run(web_signal, inbound))
        .await
        .unwrap()
        .unwrap();
    assert!(voice.attach(&mut web).is_err());

    let server = launch(frontend(&paths)).await;
    assert_eq!(
        request(server.addr, "POST", "/voice", &[], OGG)
            .await
            .status,
        404
    );
    server.stop().await;

    let mut web = frontend(&paths);
    voice.attach(&mut web).unwrap();
    let mut second_web = frontend(&paths);
    assert!(voice.attach(&mut second_web).is_err());
    assert!(VoiceFrontend::new(asr).attach(&mut web).is_err());
}

#[tokio::test]
async fn upload_rejects_invalid_identity_and_body_in_order_without_calling_asr() {
    let mut host = VoiceServer::new(1).await;
    let long = "A".repeat(65);
    let cases = [
        ("", "", "/voice?conv=%21", b"".as_slice(), "X-Seek-Device"),
        ("a b", "e", "/voice", OGG, "X-Seek-Device"),
        (&long, "e", "/voice", OGG, "X-Seek-Device"),
        ("d", "", "/voice?conv=%21", b"", "X-Seek-Voice-Event"),
        ("d", "e!", "/voice", OGG, "X-Seek-Voice-Event"),
        ("d", &long, "/voice", OGG, "X-Seek-Voice-Event"),
        ("d", "e", "/voice?conv=%21", b"", "X-Seek-Conversation"),
        ("d", "e", "/voice", b"", "empty"),
        ("d", "e", "/voice", b"RIFFgarbage", "WAV or Ogg"),
        ("d", "e", "/voice", b"NOPE1234WAVE", "WAV or Ogg"),
    ];
    for (device, event, url, body, reason) in cases {
        let response = host.upload(device, event, url, body).await;
        assert_eq!(response.status, 400, "{}", response.json());
        assert!(
            response.json()["error"].as_str().unwrap().contains(reason),
            "{}",
            response.json()
        );
    }
    let device = "Z._-".repeat(16);
    assert_eq!(
        host.upload(&device, "E._-", "/voice", OGG).await.status,
        202
    );
    let call = host.call().await;
    assert_eq!(call.audio, OGG);
    call.complete.send(Ok(("hello".into(), 1))).unwrap();
    assert_eq!(host.inbound().await.sender, device);
    host.stop().await;
}

#[tokio::test]
async fn upload_uses_web_host_auth_cookie_and_method_gates() {
    let mut host = VoiceServer::new(2).await;
    let origin = format!("http://{}", host.server.addr);
    let cookie = format!("seek_web_token={}", web_support::TOKEN);
    let id = [("X-Seek-Device", "d"), ("X-Seek-Voice-Event", "e")];
    let cases: &[(_, &[_], _)] = &[
        ("GET", &[("Host", "external.invalid")], 403),
        ("GET", &[], 401),
        ("GET", &[("Authorization", BEARER)], 405),
        ("POST", &[("Cookie", &cookie)], 403),
        (
            "POST",
            &[("Cookie", &cookie), ("Origin", "http://external.invalid")],
            403,
        ),
        (
            "POST",
            &[
                ("Cookie", &cookie),
                ("Origin", &origin),
                ("X-Seek-Token", "wrong"),
            ],
            403,
        ),
    ];
    for (method, headers, status) in cases {
        let response = request(host.server.addr, method, "/voice", headers, b"").await;
        assert_eq!(response.status, *status, "{}", response.json());
        assert!(response.json()["error"].is_string());
    }
    for header in [
        ("Origin", origin.as_str()),
        ("X-Seek-Token", web_support::TOKEN),
    ] {
        let response = request(
            host.server.addr,
            "POST",
            "/voice",
            &[id[0], id[1], ("Cookie", &cookie), header],
            OGG,
        )
        .await;
        assert_eq!(response.status, 202, "{}", response.json());
        let call = host.call().await;
        assert_eq!(call.audio, OGG);
        call.complete.send(Ok(("hello".into(), 1))).unwrap();
        assert_eq!(host.inbound().await.event_id, "e");
    }
    host.stop().await;
}

#[tokio::test]
async fn upload_caps_fixed_and_chunked_bodies_at_exactly_eight_mib() {
    const MAX: usize = 8 * 1024 * 1024;

    let mut host = VoiceServer::new(1).await;
    for chunked in [false, true] {
        for (size, status) in [(MAX + 1, 413), (MAX, 202)] {
            let mut audio = vec![0xff; size];
            audio[..4].copy_from_slice(b"OggS");
            let response = if chunked {
                let (first, second) = audio.split_at(64);
                let mut body = format!("{:x}\r\n", first.len()).into_bytes();
                body.extend_from_slice(first);
                body.extend_from_slice(format!("\r\n{:x}\r\n", second.len()).as_bytes());
                body.extend_from_slice(second);
                body.extend_from_slice(b"\r\n0\r\n\r\n");
                request(
                    host.server.addr,
                    "POST",
                    "/voice",
                    &[
                        ("Authorization", BEARER),
                        ("X-Seek-Device", "d"),
                        ("X-Seek-Voice-Event", "chunked"),
                        ("Transfer-Encoding", "chunked"),
                    ],
                    &body,
                )
                .await
            } else {
                host.upload("d", "fixed", "/voice", &audio).await
            };
            assert_eq!(
                response.status,
                status,
                "chunked={chunked}, bytes={size}: {}",
                response.json()
            );
            if status == 202 {
                let call = host.call().await;
                assert!(call.audio == audio);
                call.complete.send(Ok(("hello".into(), 121_000))).unwrap();
                assert_eq!(host.inbound().await.text, "hello");
            }
        }
    }
    host.stop().await;
}

#[tokio::test]
async fn malformed_chunked_body_fails_before_asr() {
    let mut host = VoiceServer::new(1).await;
    let response = request(
        host.server.addr,
        "POST",
        "/voice",
        &[
            ("Authorization", BEARER),
            ("X-Seek-Device", "d"),
            ("X-Seek-Voice-Event", "malformed"),
            ("Transfer-Encoding", "chunked"),
        ],
        b"4\r\nOggS\r\n?\r\n",
    )
    .await;
    assert_eq!(response.status, 400);
    assert!(
        response.json()["error"]
            .as_str()
            .unwrap()
            .contains("read body")
    );
    assert!(host.calls.try_recv().is_err());
    host.stop().await;
}

#[tokio::test]
async fn queue_acks_four_waiters_and_consumes_one_clip_at_a_time() {
    let mut host = VoiceServer::new(1).await;
    assert_eq!(host.upload("d", "e0", "/voice", b"OggS0").await.status, 202);
    let mut active = host.call().await;
    for i in 1..=4 {
        assert_eq!(
            host.upload(
                "d",
                &format!("e{i}"),
                "/voice",
                format!("OggS{i}").as_bytes()
            )
            .await
            .status,
            202
        );
    }
    let full = host.upload("d", "overflow", "/voice", OGG).await;
    assert_eq!(full.status, 503);
    assert!(full.json()["error"].as_str().unwrap().contains("full"));
    for i in 0..=4 {
        assert_eq!(active.audio, format!("OggS{i}").as_bytes());
        assert!(host.calls.try_recv().is_err(), "overlapping ASR calls");
        active.complete.send(Ok((format!("text{i}"), 20))).unwrap();
        assert_eq!(host.inbound().await.event_id, format!("e{i}"));
        if i == 4 {
            break;
        }
        active = host.call().await;
    }
    assert!(host.calls.try_recv().is_err());
    host.stop().await;
}

#[tokio::test]
async fn latest_successful_page_routes_replies_and_errors_leave_routing_intact() {
    let mut host = VoiceServer::new(1).await;
    let mut old = events(host.server.addr, "/events?conv=old").await;
    let mut new = events(host.server.addr, "/events?conv=new").await;
    for (device, page) in [("d", "old"), ("d", "new"), ("second", "new")] {
        let path = format!("/voice?conv={page}");
        assert_eq!(host.upload(device, "ok", &path, OGG).await.status, 202);
        host.call()
            .await
            .complete
            .send(Ok((device.into(), 20)))
            .unwrap();
        let stream = if page == "old" { &mut old } else { &mut new };
        assert_eq!(
            stream.next().await,
            ("voice".into(), json!({"text":device}))
        );
        assert_eq!(host.inbound().await.sender, device);
    }
    for (result, hint) in [
        (
            Err("provider returned HTTP 429".into()),
            "语音识别失败：provider returned HTTP 429",
        ),
        (Ok((" \t\n".into(), 20)), "（未识别到语音内容）"),
    ] {
        assert_eq!(
            host.upload("d", "failed", "/voice?conv=old", OGG)
                .await
                .status,
            202
        );
        host.call().await.complete.send(result).unwrap();
        assert_eq!(
            old.next().await,
            ("voice-error".into(), json!({"error":hint}))
        );
        assert!(host.inbound.try_recv().is_err());
    }
    host.reply("never-seen", "unknown device").await;
    host.reply("d", "first device").await;
    host.reply("second", "second device").await;
    for text in ["first device", "second device"] {
        assert_eq!(
            new.next().await,
            ("".into(), json!({"conv":"web:new","text":text}))
        );
    }
    host.server
        .web
        .push_handle()
        .reply(&ConvID::parse("web:old").unwrap(), "marker");
    assert_eq!(
        old.next().await,
        ("".into(), json!({"conv":"web:old","text":"marker"}))
    );
    host.stop().await;
}

#[tokio::test]
async fn header_overrides_query_and_missing_page_uses_default() {
    let mut host = VoiceServer::new(1).await;
    let mut default = events(host.server.addr, "/events").await;
    let mut header = events(host.server.addr, "/events?conv=header").await;
    for (path, conversation) in [("/voice?conv=%21", "header"), ("/voice", "")] {
        let response = request(
            host.server.addr,
            "POST",
            path,
            &[
                ("Authorization", BEARER),
                ("X-Seek-Device", "d"),
                ("X-Seek-Voice-Event", "e"),
                ("X-Seek-Conversation", conversation),
            ],
            OGG,
        )
        .await;
        assert_eq!(response.status, 202, "{}", response.json());
        host.call()
            .await
            .complete
            .send(Ok(("hello".into(), 1)))
            .unwrap();
        let stream = if conversation.is_empty() {
            &mut default
        } else {
            &mut header
        };
        assert_eq!(
            stream.next().await,
            ("voice".into(), json!({"text":"hello"}))
        );
        assert_eq!(host.inbound().await.event_id, "e");
    }
    host.stop().await;
}

#[tokio::test]
async fn successful_upload_at_device_capacity_clears_previous_routes() {
    let mut host = VoiceServer::new(1).await;
    for i in 0..=1024 {
        assert_eq!(
            host.upload(&format!("d{i}"), "e", "/voice", OGG)
                .await
                .status,
            202
        );
        host.call()
            .await
            .complete
            .send(Ok(("hello".into(), 1)))
            .unwrap();
        assert_eq!(host.inbound().await.sender, format!("d{i}"));
        if i == 1023 {
            let mut page = events(host.server.addr, "/events").await;
            host.reply("d0", "still registered").await;
            assert_eq!(
                page.next().await,
                (
                    "".into(),
                    json!({"conv":"web:default","text":"still registered"})
                )
            );
        }
    }
    let mut page = events(host.server.addr, "/events").await;
    host.reply("d0", "stale").await;
    host.reply("d1023", "also stale").await;
    host.reply("d1024", "fresh").await;
    assert_eq!(
        page.next().await,
        ("".into(), json!({"conv":"web:default","text":"fresh"}))
    );
    host.stop().await;
}

#[tokio::test]
async fn parent_cancellation_drops_transcription_and_closes_uploads_without_error_frame() {
    let mut host = VoiceServer::new(1).await;
    let mut page = events(host.server.addr, "/events").await;
    assert_eq!(host.upload("d", "active", "/voice", OGG).await.status, 202);
    let delayed = host.call().await;
    assert_eq!(host.upload("d", "queued", "/voice", OGG).await.status, 202);
    host.cancel.cancel();
    // Its result is already available before the cancelled worker can poll it.
    let _ = delayed.complete.send(Ok(("late".into(), 1)));
    timeout(LIMIT, &mut host.task).await.unwrap().unwrap();
    assert_eq!(timeout(LIMIT, host.inbound.recv()).await.unwrap(), None);
    assert!(host.calls.try_recv().is_err());
    host.reply("d", "late route").await;
    host.server
        .web
        .push_handle()
        .reply(&ConvID::parse("web:default").unwrap(), "marker");
    assert_eq!(
        page.next().await,
        ("".into(), json!({"conv":"web:default","text":"marker"}))
    );
    assert_eq!(host.upload("d", "closed", "/voice", OGG).await.status, 503);
    host.server.stop().await;
}

#[tokio::test]
async fn cancellation_releases_inbound_backpressure_and_closes_uploads() {
    let mut host = VoiceServer::new(1).await;
    let mut page = events(host.server.addr, "/events").await;
    for event in ["first", "blocked"] {
        assert_eq!(host.upload("d", event, "/voice", OGG).await.status, 202);
        host.call()
            .await
            .complete
            .send(Ok((event.into(), 1)))
            .unwrap();
        assert_eq!(page.next().await, ("voice".into(), json!({"text":event})));
    }
    host.cancel.cancel();
    timeout(LIMIT, &mut host.task).await.unwrap().unwrap();
    assert_eq!(host.inbound().await.event_id, "first");
    assert_eq!(timeout(LIMIT, host.inbound.recv()).await.unwrap(), None);
    assert_eq!(host.upload("d", "closed", "/voice", OGG).await.status, 503);
    host.server.stop().await;
}

#[tokio::test]
async fn router_binds_web_and_voice_independently_and_deduplicates_voice_events() {
    use arbitrate_surfaces::controlplane::{
        BindingStore, Executor, ExecutorConfig, Router, RouterConfig, ServeConfig, serve,
    };

    let root = TempDir::new("router-voice");
    let web_project = TempDir::new("router-voice-web-project");
    let voice_project = TempDir::new("router-voice-audio-project");
    let paths = Paths::from_root(root.path());
    let mut web = frontend(&paths);
    let (calls_tx, mut calls) = mpsc::unbounded_channel();
    let mut voice = VoiceFrontend::new(Arc::new(ControlledAsr(calls_tx)));
    voice.attach(&mut web).unwrap();
    let web = Arc::new(web);
    let ports: Vec<Arc<dyn Frontend>> = vec![web.clone(), Arc::new(voice)];
    let store = Arc::new(BindingStore::open_at(paths.serve_bindings()));
    let router = Arc::new(Router::new(
        ports.clone(),
        store.clone(),
        Arc::new(Executor::new(ExecutorConfig::default())),
        RouterConfig::default(),
    ));
    let (cancel, signal) = CancelSource::new();
    let (handled, mut completed) = mpsc::unbounded_channel();
    let task = tokio::spawn(serve(
        signal,
        ports,
        move |signal, input| {
            let router = router.clone();
            let handled = handled.clone();
            async move {
                router.handle(signal, input).await;
                handled.send(()).unwrap();
            }
        },
        ServeConfig::default(),
    ));
    let addr = timeout(LIMIT, web.listening_addr()).await.unwrap();
    let mut stream = events(addr, "/events?conv=same").await;
    let web_bind = format!("/bind {}", web_project.path().display());
    let response = request(
        addr,
        "POST",
        "/msg?conv=same",
        &[("Authorization", BEARER)],
        &serde_json::to_vec(&json!({"text":web_bind})).unwrap(),
    )
    .await;
    assert_eq!(response.status, 202);
    let (name, reply) = stream.next().await;
    assert!(name.is_empty());
    assert_eq!(reply["conv"], "web:same");
    assert!(reply["text"].as_str().unwrap().contains("已绑定项目"));
    timeout(LIMIT, completed.recv()).await.unwrap().unwrap();

    let voice_bind = format!("/bind {}", voice_project.path().display());
    for transcript in [voice_bind.as_str(), "/new"] {
        let response = request(
            addr,
            "POST",
            "/voice?conv=same",
            &[
                ("Authorization", BEARER),
                ("X-Seek-Device", "same"),
                ("X-Seek-Voice-Event", "same-event"),
            ],
            OGG,
        )
        .await;
        assert_eq!(response.status, 202);
        timeout(LIMIT, calls.recv())
            .await
            .unwrap()
            .unwrap()
            .complete
            .send(Ok((transcript.into(), 1)))
            .unwrap();
        assert_eq!(
            stream.next().await,
            ("voice".into(), json!({"text":transcript}))
        );
        timeout(LIMIT, completed.recv()).await.unwrap().unwrap();
        if transcript == voice_bind {
            let (name, reply) = stream.next().await;
            let text = reply["text"].as_str().unwrap();
            assert!(name.is_empty() && text.contains("已绑定项目"));
            assert_eq!(reply, json!({"conv":"web:same","text":text}));
        }
    }
    // The repeated event was echoed and routed, but its /new command never replied.
    web.push_handle()
        .reply(&ConvID::parse("web:same").unwrap(), "marker");
    assert_eq!(
        stream.next().await,
        ("".into(), json!({"conv":"web:same","text":"marker"}))
    );
    for (conv, project) in [
        ("web:same", web_project.path()),
        ("voice:same", voice_project.path()),
    ] {
        let binding = store.get(&ConvID::parse(conv).unwrap()).unwrap();
        assert_eq!(
            std::fs::canonicalize(binding.project_path).unwrap(),
            std::fs::canonicalize(project).unwrap(),
        );
    }
    cancel.cancel();
    timeout(LIMIT, task).await.unwrap().unwrap().unwrap();
}
