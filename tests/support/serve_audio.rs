use super::{MockHttp, Reply, Value, WAIT, json};
use arbitrate_deepseek::Client;
use arbitrate_surfaces::controlplane::{
    DeepSeekVoiceAsr, VoiceAsr,
    speaker::{DeepSeekVoiceTts, VoiceTts},
};
use arbitrate_tools::cancel::CancelSource;
use std::sync::{Arc, Condvar, Mutex};
use tokio::{sync::Notify, time::timeout};

fn client(server: &MockHttp) -> Client {
    Client::with_options(
        "test-key".into(),
        format!("http://{}/", server.addr).parse().unwrap(),
        WAIT,
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
}

#[tokio::test]
async fn adapters_use_original_bytes_and_wav() {
    let server = MockHttp::start(vec![
        Reply::Json {
            status: 200,
            body: json!({"text":" hello ","duration_ms":871}).to_string(),
        },
        Reply::Bytes {
            content_type: "audio/wav".into(),
            body: b"wav bytes".to_vec(),
        },
    ]);
    let (_stop, signal) = CancelSource::new();
    let asr = DeepSeekVoiceAsr::with_client(client(&server));
    let tts = DeepSeekVoiceTts::with_client(client(&server));
    let clip = b"OggS\xff\x12\x00";
    assert_eq!(
        asr.transcribe(signal.clone(), clip).await.unwrap(),
        (" hello ".into(), 871)
    );
    assert_eq!(
        tts.synthesize(signal.clone(), "汉A").await.unwrap(),
        b"wav bytes"
    );
    assert!(tts.synthesize(signal, &"汉".repeat(5001)).await.is_err());
    let calls = server.requests.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].path, "/v1/tools/asr");
    assert!(
        calls[0]
            .raw_body
            .windows(clip.len())
            .any(|part| part == clip)
    );
    assert_eq!(calls[1].path, "/v1/tools/tts");
    assert_eq!(
        serde_json::from_str::<Value>(&calls[1].body).unwrap(),
        json!({"text":"汉A","format":"wav"})
    );
}

#[tokio::test]
async fn errors_redact_provider_payload_and_limit_retries() {
    let server = MockHttp::start(vec![
        Reply::Json {
            status: 503,
            body: "secret-marker".into()
        };
        3
    ]);
    let (_stop, signal) = CancelSource::new();
    let asr = DeepSeekVoiceAsr::with_client(client(&server).with_sleeper(|_| async {}));
    let reason = asr.transcribe(signal, b"OggS").await.unwrap_err();
    assert!(reason.contains("503") && !reason.contains("secret-marker"));
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn parent_cancellation_interrupts_backoff_and_pending_request() {
    let server = MockHttp::start(vec![Reply::Json {
        status: 429,
        body: "busy".into(),
    }]);
    let entered = Arc::new(Notify::new());
    let waiting = entered.clone();
    let tts = DeepSeekVoiceTts::with_client(client(&server).with_sleeper(move |_| {
        waiting.notify_one();
        std::future::pending()
    }));
    let (stop, parent) = CancelSource::new();
    let (_child, signal) = parent.child();
    let result = tokio::spawn(async move { tts.synthesize(signal, "speak").await });
    timeout(WAIT, entered.notified()).await.unwrap();
    stop.cancel();
    assert!(
        timeout(WAIT, result)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err()
            .contains("cancel")
    );
    assert_eq!(server.requests.lock().unwrap().len(), 1);

    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let server = MockHttp::start(vec![Reply::PausedHeaders {
        release: release.clone(),
    }]);
    let asr = DeepSeekVoiceAsr::with_client(client(&server));
    let (stop, parent) = CancelSource::new();
    let (_child, signal) = parent.child();
    let result = tokio::spawn(async move { asr.transcribe(signal, b"OggS").await });
    timeout(WAIT, async {
        while server.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    stop.cancel();
    let outcome = timeout(WAIT, result).await;
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert!(outcome.unwrap().unwrap().unwrap_err().contains("cancel"));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn provider_error_is_redacted_on_page_and_stderr() {
    use super::{Paths, Process, TempRoot, Web, isolated_command};
    use arbitrate_surfaces::controlplane::{Frontend, VoiceFrontend, WebConfig, WebFrontend};
    use tokio::sync::mpsc;

    const CHILD: &str = "ARBITRATE_TEST_ASR_DIAGNOSTICS";
    const MARKER: &str = "private-provider-payload";
    if std::env::var_os(CHILD).is_none() {
        let root = TempRoot::new("asr-redaction");
        let mut command = isolated_command(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "audio::provider_error_is_redacted_on_page_and_stderr",
                "--nocapture",
            ])
            .env(CHILD, "1");
        let mut process = Process::spawn(&root, &mut command);
        // libtest itself writes to stdout. Only application stderr is under test.
        let status = timeout(WAIT, async {
            loop {
                if let Some(status) = process.child.try_wait().unwrap() {
                    break status;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let log = std::fs::read_to_string(&process.log).unwrap();
        assert!(!log.contains(MARKER));
        assert!(status.success() && log.contains("HTTP 400"), "{log}");
        return;
    }

    let root = TempRoot::new("asr-page");
    let paths = Paths::from_root(root.user_root());
    let token = "private-test-token-12345678";
    std::fs::create_dir_all(paths.serve_dir()).unwrap();
    std::fs::write(paths.serve_web_token(), token).unwrap();
    let mock = MockHttp::start(vec![Reply::Json {
        status: 400,
        body: MARKER.into(),
    }]);
    let mut voice = VoiceFrontend::new(Arc::new(DeepSeekVoiceAsr::with_client(client(&mock))));
    let mut web = WebFrontend::new(WebConfig {
        addr: "127.0.0.1:0".into(),
        paths: Some(paths),
        banner: Some(Arc::new(Mutex::new(Box::new(std::io::sink())))),
        ..Default::default()
    });
    voice.attach(&mut web).unwrap();
    let (stop, signal) = CancelSource::new();
    let (tx, mut inbound) = mpsc::channel(1);
    let run = async {
        let addr = web.listening_addr().await;
        let page = Web {
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(WAIT)
                .build()
                .unwrap(),
            base: format!("http://{addr}"),
            token: token.into(),
        };
        let mut stream = page.events().await;
        let result = page
            .post("/voice")
            .header("X-Seek-Device", "d")
            .header("X-Seek-Voice-Event", "error")
            .body("OggSsample")
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), 202);
        let frame = stream.frame().await;
        assert!(frame.starts_with("event: voice-error") && frame.contains("HTTP 400"));
        assert!(!frame.contains(MARKER));
        assert!(inbound.try_recv().is_err());
        stop.cancel();
        Ok::<_, arbitrate_surfaces::controlplane::FrontendError>(())
    };
    timeout(std::time::Duration::from_secs(15), async {
        tokio::try_join!(
            web.run(signal.clone(), tx.clone()),
            voice.run(signal, tx),
            run
        )
    })
    .await
    .unwrap()
    .unwrap();
}
