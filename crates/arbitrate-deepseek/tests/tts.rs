#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::{future, time::Duration};

use arbitrate_deepseek::{
    Client, Error, TTS_AUDIO_PCM, TTS_AUDIO_WAV, TTS_MAX_BILLABLE_CHARS, TTS_MAX_BODY_BYTES,
    TTS_VOICE_STELLA, TTS_VOICE_TIDE, TtsRequest,
};
use mock_http::{MockHttp, Recorded, Reply};
use serde_json::{Value, json};
use tokio::sync::watch;

const AUDIO: &[u8] = b"\0\xff\x80\r\n";

fn client(server: &MockHttp) -> Client {
    Client::with_options(
        "fixture-key".into(),
        format!("http://{}/proxy", server.addr).parse().unwrap(),
        Duration::from_secs(5),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|delay| {
        assert_eq!(delay, Duration::from_millis(500));
        future::ready(())
    })
}

fn binary() -> Reply {
    Reply::Bytes {
        content_type: "application/octet-stream".into(),
        body: AUDIO.to_vec(),
    }
}

fn request(text: &str, voice_id: &str, format: &str) -> TtsRequest {
    TtsRequest {
        text: text.into(),
        voice_id: voice_id.into(),
        format: format.into(),
    }
}

fn assert_wire(request: &Recorded, expected: &Value) {
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/proxy/v1/tools/tts");
    let header = |key| {
        request
            .headers
            .iter()
            .find(|(name, _)| name == key)
            .unwrap()
            .1
            .as_slice()
    };
    assert_eq!(header("authorization"), b"Bearer fixture-key");
    assert_eq!(header("content-type"), b"application/json");
    assert_eq!(header("accept"), b"application/json");
    assert_eq!(
        serde_json::from_slice::<Value>(&request.raw_body).unwrap(),
        *expected
    );
}

#[tokio::test]
async fn sends_verbatim_text_and_omits_default_options() {
    let text = " **测试**\n音声 🎧 ";
    let server = MockHttp::start(vec![binary(), binary(), binary()]);
    let client = client(&server);
    let (_sender, mut cancel) = watch::channel(false);
    for (voice, format) in [
        ("", ""),
        (TTS_VOICE_STELLA, TTS_AUDIO_WAV),
        (TTS_VOICE_TIDE, TTS_AUDIO_PCM),
    ] {
        assert_eq!(
            client
                .tts(&request(text, voice, format), &mut cancel)
                .await
                .unwrap(),
            AUDIO
        );
    }
    let requests = server.requests.lock().unwrap();
    for (recorded, expected) in requests.iter().zip([
        json!({"text": text}),
        json!({"text": text, "voice_id": "stella", "format": "wav"}),
        json!({"text": text, "voice_id": "tide", "format": "pcm"}),
    ]) {
        assert_wire(recorded, &expected);
    }
    assert_eq!(requests.len(), 3);
}

#[tokio::test]
async fn enforces_billing_character_limits_and_closed_voice_and_format_sets() {
    assert_eq!(TTS_MAX_BILLABLE_CHARS, 10_000);
    assert_eq!(TTS_MAX_BODY_BYTES, 64 * 1024);
    let prefix = "a".repeat(9_997) + "々"; // U+3005 is Han, for 9,999 billable characters.
    let exact = prefix.clone() + "〆"; // U+3006 is outside Script=Han.
    let oversized = prefix.clone() + "𠀀"; // U+20000 is Han.
    let controls = "\0".repeat(TTS_MAX_BILLABLE_CHARS);

    let server = MockHttp::start(vec![binary(), binary(), binary()]);
    let client = client(&server);
    let (_sender, mut cancel) = watch::channel(false);
    for invalid in [
        request("", "", ""),
        request(&oversized, "", ""),
        request("hello", "Stella", ""),
        request("hello", "unknown", ""),
        request("hello", "", "opus"),
        request("hello", "", "WAV"),
    ] {
        assert!(matches!(
            client.tts(&invalid, &mut cancel).await,
            Err(Error::RequestConfig(_))
        ));
    }
    assert!(server.requests.lock().unwrap().is_empty());
    for text in [&prefix, &exact, &controls] {
        assert_eq!(
            client
                .tts(&request(text, "", ""), &mut cancel)
                .await
                .unwrap(),
            AUDIO
        );
    }
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let body = &requests[2].raw_body;
    assert_eq!(body.len(), 60_011);
    assert!(body.len() < TTS_MAX_BODY_BYTES);
    assert_wire(&requests[2], &json!({"text": controls}));
}

#[tokio::test]
async fn retries_truncation_and_transient_statuses_with_identical_json_bytes() {
    let request = request("speak", "tide", "pcm");
    for first in [
        Reply::Truncated {
            status: 200,
            prefix: AUDIO[..2].to_vec(),
            missing: 4,
        },
        Reply::Json {
            status: 429,
            body: "{}".into(),
        },
        Reply::Json {
            status: 503,
            body: "unavailable".into(),
        },
    ] {
        let server = MockHttp::start(vec![first, binary()]);
        let (_sender, mut cancel) = watch::channel(false);
        assert_eq!(
            client(&server).tts(&request, &mut cancel).await.unwrap(),
            AUDIO
        );
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_wire(
            &requests[0],
            &json!({"text": "speak", "voice_id": "tide", "format": "pcm"}),
        );
        assert_eq!(requests[0].raw_body, requests[1].raw_body);
    }
}

#[tokio::test]
async fn exhausted_binary_body_reads_report_two_transport_attempts() {
    let cut = Reply::Truncated {
        status: 200,
        prefix: AUDIO[..2].to_vec(),
        missing: 4,
    };
    let server = MockHttp::start(vec![cut.clone(), cut, binary()]);
    let (_sender, mut cancel) = watch::channel(false);
    let result = client(&server)
        .tts(&request("speak", "", ""), &mut cancel)
        .await;
    let Err(Error::Exhausted {
        attempts: 2,
        source,
    }) = result
    else {
        panic!("expected to exhaust the two attempts: {result:?}");
    };
    let Error::Transport(source) = *source else {
        panic!("expected transport failure");
    };
    assert!(source.url().is_none());
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

fn empty_audio() -> Reply {
    Reply::Bytes {
        content_type: "audio/wav".into(),
        body: Vec::new(),
    }
}

#[tokio::test]
async fn empty_success_can_recover_with_the_same_request() {
    let server = MockHttp::start(vec![empty_audio(), binary()]);
    let (_sender, mut cancel) = watch::channel(false);
    let result = client(&server)
        .tts(&request("speak", "", ""), &mut cancel)
        .await
        .unwrap();
    assert_eq!(result, AUDIO);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].raw_body, requests[1].raw_body);
}

#[tokio::test]
async fn two_empty_success_bodies_exhaust_the_retry_budget() {
    let server = MockHttp::start(vec![empty_audio(), empty_audio(), binary()]);
    let (_sender, mut cancel) = watch::channel(false);
    let Err(Error::Exhausted {
        attempts: 2,
        source,
    }) = client(&server)
        .tts(&request("speak", "", ""), &mut cancel)
        .await
    else {
        panic!("expected exhausted empty audio responses");
    };
    assert!(matches!(*source, Error::EmptyAudio));
    assert_eq!(
        source.to_string(),
        "deepseek: tts returned an empty audio body"
    );
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn api_bad_request_is_final() {
    let request = request("speak", "", "");
    let (_sender, mut cancel) = watch::channel(false);
    let bad = MockHttp::start(vec![Reply::Json {
        status: 400,
        body: r#"{"error":{"type":"invalid_request","code":"rejected","message":"rejected text"}}"#.into(),
    }, binary()]);
    let Err(Error::Api(error)) = client(&bad).tts(&request, &mut cancel).await else {
        panic!("expected API error");
    };
    assert_eq!(error.status, 400);
    assert_eq!(error.kind, "invalid_request");
    assert_eq!(error.code, "rejected");
    assert_eq!(error.message, "rejected text");
    assert_eq!(bad.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn tts_cancels_while_the_response_body_is_open() {
    let (body_sent, first_part) = std::sync::mpsc::channel();
    let (disconnected, closed) = std::sync::mpsc::channel();
    let server = MockHttp::start(vec![Reply::SseUntilDisconnect {
        chunks: vec!["partial audio".into()],
        body_sent: Some(body_sent),
        disconnected,
    }]);
    let client = client(&server);
    let (sender, mut cancel) = watch::channel(false);
    let task =
        tokio::spawn(async move { client.tts(&request("speak", "", ""), &mut cancel).await });
    let limit = Duration::from_secs(2);
    tokio::task::spawn_blocking(move || first_part.recv_timeout(limit))
        .await
        .unwrap()
        .unwrap();
    sender.send(true).unwrap();
    let result = tokio::time::timeout(limit, task).await.unwrap().unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    tokio::task::spawn_blocking(move || closed.recv_timeout(limit))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}
