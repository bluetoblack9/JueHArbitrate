#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::{future, time::Duration};

use arbitrate_deepseek::{ASR_MAX_BYTES, ASR_MAX_SECONDS, AsrResponse, Client, Error};
use mock_http::{MockHttp, Recorded, Reply};
use tokio::sync::watch;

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

const WAV_MAGIC: &[u8] = b"RIFF\0\0\0\0WAVE";

fn wave(rate: u32, data_len: usize, declared_data_len: u32) -> Vec<u8> {
    let mut wave = WAV_MAGIC.to_vec();
    wave.extend_from_slice(b"fmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0");
    wave.extend_from_slice(&rate.to_le_bytes());
    wave.extend_from_slice(b"\x02\0\x10\0");
    wave.extend_from_slice(b"LIST\x05\0\0\0INFO!\0");
    wave.extend_from_slice(b"data");
    wave.extend_from_slice(&declared_data_len.to_le_bytes());
    wave.resize(wave.len() + data_len, 0xff);
    if !data_len.is_multiple_of(2) && declared_data_len == u32::try_from(data_len).unwrap() {
        wave.push(0);
    }
    let riff_size = u32::try_from(wave.len() - 8).unwrap();
    wave[4..8].copy_from_slice(&riff_size.to_le_bytes());
    wave
}

fn success() -> Reply {
    Reply::Json {
        status: 200,
        body: r#"{"request_id":"asr-fixture","text":"测试","duration_ms":1201}"#.into(),
    }
}

fn assert_audio(request: &Recorded, name: &str, audio: &[u8]) {
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/proxy/v1/tools/asr");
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
        line == format!("Content-Disposition: form-data; name=\"file\"; filename=\"{name}\"")
    }));
    assert!(
        headers
            .lines()
            .any(|line| { line.eq_ignore_ascii_case("content-type: application/octet-stream") })
    );
    assert_eq!(
        part[split + 4..].strip_suffix(end.as_bytes()).unwrap(),
        audio
    );
}

#[tokio::test]
async fn retries_the_same_single_file_for_both_container_names() {
    let wav = wave(16_000, 4, 4);
    let ogg = b"OggS\x00\xff\r\n";
    for (name, audio) in [("audio.wav", wav.as_slice()), ("audio.ogg", ogg.as_slice())] {
        for first in [
            Reply::Json {
                status: 503,
                body: "busy".into(),
            },
            Reply::Json {
                status: 429,
                body: "{}".into(),
            },
            Reply::Json {
                status: 200,
                body: "[]".into(),
            },
            Reply::Truncated {
                status: 200,
                prefix: b"{".to_vec(),
                missing: 4,
            },
        ] {
            let server = MockHttp::start(vec![first, success()]);
            let (_sender, mut cancel) = watch::channel(false);
            let result = client(&server).asr(audio, &mut cancel).await.unwrap();
            assert_eq!(
                result,
                AsrResponse {
                    request_id: "asr-fixture".into(),
                    text: "测试".into(),
                    duration_ms: 1201
                }
            );
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            for request in requests.iter() {
                assert_audio(request, name, audio);
            }
        }
    }
}

#[tokio::test]
async fn enforces_byte_and_exact_duration_limits_before_sending() {
    assert_eq!(ASR_MAX_BYTES, 8 * 1024 * 1024);
    assert_eq!(ASR_MAX_SECONDS, 120);
    let server = MockHttp::start(vec![]);
    let client = client(&server);
    let (_sender, mut cancel) = watch::channel(false);
    let mut giant = vec![0; ASR_MAX_BYTES + 1];
    giant[..4].copy_from_slice(b"OggS");
    for audio in [
        &[][..],
        b"RIFF\0\0\0\0NOPE",
        &giant,
        &wave(16_000, 1_920_001, 1_920_001),
        &wave(16_000, 1_920_001, u32::MAX),
    ] {
        assert!(matches!(
            client.asr(audio, &mut cancel).await,
            Err(Error::RequestConfig(_))
        ));
    }
    giant.pop();
    let (_sender, mut cancelled) = watch::channel(true);
    assert!(matches!(
        client.asr(&giant, &mut cancelled).await,
        Err(Error::Cancelled)
    ));
    assert!(server.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sends_exact_boundary_and_defers_indeterminate_duration_to_the_server() {
    let exact = wave(16_000, 1_920_000, 1_920_000);
    let placeholder = wave(16_000, 1_920_000, u32::MAX);
    let no_rate = wave(0, 6, 6);
    let mut short_fmt = b"RIFF\0\0\0\0WAVEfmt \0\0\0\0data\x79\0\0\0\x01\0\0\0".to_vec();
    short_fmt.resize(12 + 8 + 8 + 121 + 1, 0);
    let unskippable = b"RIFF\0\0\0\0WAVELIST\xff\xff\xff\xff";
    let mut truncated_fmt = b"RIFF\0\0\0\0WAVEdata\x79\0\0\0".to_vec();
    truncated_fmt.extend([0; 122]); // 121 data bytes and one pad byte.
    truncated_fmt.extend_from_slice(b"fmt \xff\xff\xff\xff");
    truncated_fmt.extend([0; 8]);
    truncated_fmt.extend_from_slice(&1u32.to_le_bytes());
    let cases = [
        exact.as_slice(),
        placeholder.as_slice(),
        no_rate.as_slice(),
        WAV_MAGIC,
        short_fmt.as_slice(),
        truncated_fmt.as_slice(),
        unskippable.as_slice(),
    ];
    let server = MockHttp::start(cases.iter().map(|_| success()).collect());
    let client = client(&server);
    let (_sender, mut cancel) = watch::channel(false);
    for audio in cases {
        client.asr(audio, &mut cancel).await.unwrap();
    }
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), cases.len());
    for (request, audio) in requests.iter().zip(cases) {
        assert_audio(request, "audio.wav", audio);
    }
}

#[tokio::test]
async fn returns_the_server_error_once_for_a_recognizable_but_invalid_clip() {
    let server = MockHttp::start(vec![Reply::Json {
        status: 400,
        body: r#"{"error":{"code":"unsupported_audio","message":"Unsupported audio"}}"#.into(),
    }]);
    let (_sender, mut cancel) = watch::channel(false);
    let Err(Error::Api(error)) = client(&server).asr(b"OggS", &mut cancel).await else {
        panic!("expected an API error");
    };
    assert_eq!(error.status, 400);
    assert_eq!(error.code, "unsupported_audio");
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}
