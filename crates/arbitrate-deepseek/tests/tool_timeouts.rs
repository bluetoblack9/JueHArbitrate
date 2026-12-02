#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::future;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use arbitrate_deepseek::{Client, Error, FimRequest, SearchRequest, TtsRequest};
use mock_http::{MockHttp, Recorded, Reply};
use tokio::sync::watch;

const SHORT_TIMEOUT: Duration = Duration::from_millis(150);
const TEST_GUARD: Duration = Duration::from_secs(5);
const OGG_AUDIO: &[u8] = b"OggS\x00\x02fixture-audio";
const TTS_AUDIO: &[u8] = b"\x00\xff\x10\x20";

struct ReleaseGuard(Arc<(Mutex<bool>, Condvar)>);

impl ReleaseGuard {
    fn new() -> (Self, Arc<(Mutex<bool>, Condvar)>) {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        (Self(gate.clone()), gate)
    }
}

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }
}

fn client(server: &MockHttp, timeout: Duration) -> Client {
    Client::with_options(
        "fixture-key".into(),
        format!("http://{}/proxy", server.addr).parse().unwrap(),
        timeout,
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|delay| {
        assert_eq!(delay, Duration::from_millis(500));
        future::ready(())
    })
}

fn assert_exhausted_timeout(error: Error) {
    match error {
        Error::Exhausted { attempts, source } => {
            assert_eq!(attempts, 2);
            match *source {
                Error::Transport(err) => {
                    assert!(err.is_timeout(), "expected timeout transport error: {err}");
                    assert!(err.url().is_none(), "transport error must redact URL");
                }
                other => panic!("expected Transport timeout cause, got {other:?}"),
            }
        }
        other => panic!("expected Exhausted after 2 timeouts, got {other:?}"),
    }
}

fn assert_asr_multipart(request: &Recorded, filename: &str, audio: &[u8]) {
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/proxy/v1/tools/asr");
    let header = |key: &str| {
        request
            .headers
            .iter()
            .find(|(name, _)| name == key)
            .unwrap()
            .1
            .as_slice()
    };
    assert_eq!(header("authorization"), b"Bearer fixture-key");
    let boundary = std::str::from_utf8(header("content-type"))
        .unwrap()
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let start = format!("--{boundary}\r\n");
    let end = format!("\r\n--{boundary}--\r\n");
    let part = request.raw_body.strip_prefix(start.as_bytes()).unwrap();
    let split = part
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .unwrap();
    let headers = std::str::from_utf8(&part[..split]).unwrap();
    assert!(headers.lines().any(|line| {
        line == format!("Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"")
    }));
    assert!(
        headers
            .lines()
            .any(|line| line.eq_ignore_ascii_case("content-type: application/octet-stream"))
    );
    assert_eq!(
        part[split + 4..].strip_suffix(end.as_bytes()).unwrap(),
        audio
    );
}

#[tokio::test]
async fn tool_endpoints_exhaust_two_attempts_on_header_timeout() {
    // 1. FIM
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders {
                release: release.clone(),
            },
            Reply::PausedHeaders { release },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = FimRequest {
            prompt: "fn main() {".into(),
            ..FimRequest::default()
        };
        let err = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).fim(&request, &mut cancel),
        )
        .await
        .expect("fim timeout must fire")
        .unwrap_err();
        assert_exhausted_timeout(err);
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }

    // 2. Search
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders {
                release: release.clone(),
            },
            Reply::PausedHeaders { release },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = SearchRequest {
            query: "rust".into(),
            count: 3,
        };
        let err = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).search(&request, &mut cancel),
        )
        .await
        .expect("search timeout must fire")
        .unwrap_err();
        assert_exhausted_timeout(err);
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }

    // 3. ASR
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders {
                release: release.clone(),
            },
            Reply::PausedHeaders { release },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let err = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).asr(OGG_AUDIO, &mut cancel),
        )
        .await
        .expect("asr timeout must fire")
        .unwrap_err();
        assert_exhausted_timeout(err);
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }

    // 4. TTS
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders {
                release: release.clone(),
            },
            Reply::PausedHeaders { release },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = TtsRequest {
            text: "hello".into(),
            voice_id: String::new(),
            format: String::new(),
        };
        let err = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).tts(&request, &mut cancel),
        )
        .await
        .expect("tts timeout must fire")
        .unwrap_err();
        assert_exhausted_timeout(err);
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn tool_endpoints_recover_on_second_attempt_after_header_timeout() {
    // 1. FIM
    {
        let (_guard, release) = ReleaseGuard::new();
        let body = r#"{"id":"cmpl-1","choices":[{"index":0,"text":"ok","finish_reason":"stop"}]}"#;
        let server = MockHttp::start(vec![
            Reply::PausedHeaders { release },
            Reply::Json {
                status: 200,
                body: body.into(),
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = FimRequest {
            prompt: "prefix".into(),
            ..FimRequest::default()
        };
        let response = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).fim(&request, &mut cancel),
        )
        .await
        .expect("fim retry must complete")
        .unwrap();
        assert_eq!(response.choices[0].text, "ok");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, requests[1].raw_body);
    }

    // 2. Search
    {
        let (_guard, release) = ReleaseGuard::new();
        let body = r#"{"results":[{"title":"Recovered","url":"https://fixture.invalid"}]}"#;
        let server = MockHttp::start(vec![
            Reply::PausedHeaders { release },
            Reply::Json {
                status: 200,
                body: body.into(),
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = SearchRequest {
            query: "timeout".into(),
            count: 1,
        };
        let response = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).search(&request, &mut cancel),
        )
        .await
        .expect("search retry must complete")
        .unwrap();
        assert_eq!(response.results[0].title, "Recovered");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, requests[1].raw_body);
    }

    // 3. ASR
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders { release },
            Reply::Json {
                status: 200,
                body: r#"{"request_id":"asr-1","text":"ok","duration_ms":500}"#.into(),
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let response = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).asr(OGG_AUDIO, &mut cancel),
        )
        .await
        .expect("asr retry must complete")
        .unwrap();
        assert_eq!(response.text, "ok");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_asr_multipart(&requests[0], "audio.ogg", OGG_AUDIO);
        assert_asr_multipart(&requests[1], "audio.ogg", OGG_AUDIO);
    }

    // 4. TTS
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedHeaders { release },
            Reply::Bytes {
                content_type: "application/octet-stream".into(),
                body: TTS_AUDIO.to_vec(),
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = TtsRequest {
            text: "ok".into(),
            voice_id: String::new(),
            format: String::new(),
        };
        let audio = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).tts(&request, &mut cancel),
        )
        .await
        .expect("tts retry must complete")
        .unwrap();
        assert_eq!(audio, TTS_AUDIO);
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].raw_body, requests[1].raw_body);
    }
}

#[tokio::test]
async fn tool_endpoints_timeout_during_stalled_body_read() {
    // FIM mid-body stall recovers on attempt 2.
    {
        let (_guard, release) = ReleaseGuard::new();
        let body =
            r#"{"id":"cmpl-2","choices":[{"index":0,"text":"done","finish_reason":"stop"}]}"#;
        let server = MockHttp::start(vec![
            Reply::PausedSse {
                first: r#"{"id":"partial"#.into(),
                release,
            },
            Reply::Json {
                status: 200,
                body: body.into(),
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = FimRequest {
            prompt: "mid-body".into(),
            ..FimRequest::default()
        };
        let response = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).fim(&request, &mut cancel),
        )
        .await
        .expect("fim mid-body timeout must recover")
        .unwrap();
        assert_eq!(response.choices[0].text, "done");
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }

    // TTS mid-body stall on both attempts exhausts with Timeout.
    {
        let (_guard, release) = ReleaseGuard::new();
        let server = MockHttp::start(vec![
            Reply::PausedSse {
                first: "part".into(),
                release: release.clone(),
            },
            Reply::PausedSse {
                first: "part".into(),
                release,
            },
        ]);
        let (_tx, mut cancel) = watch::channel(false);
        let request = TtsRequest {
            text: "mid-body".into(),
            voice_id: String::new(),
            format: String::new(),
        };
        let err = tokio::time::timeout(
            TEST_GUARD,
            client(&server, SHORT_TIMEOUT).tts(&request, &mut cancel),
        )
        .await
        .expect("tts mid-body timeout must fire")
        .unwrap_err();
        assert_exhausted_timeout(err);
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }
}
