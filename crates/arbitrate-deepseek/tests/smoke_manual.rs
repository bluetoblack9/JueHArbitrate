#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::future;
use std::time::Duration;

use arbitrate_core::types::Message;
use arbitrate_deepseek::wire::{ChatRequest, MODEL_V41_FLASH};
use arbitrate_deepseek::{
    Client, Error, FILE_PURPOSE_TEXT_RECOGNITION, FileUploadRequest, StreamEvent, TTS_AUDIO_WAV,
    TTS_VOICE_STELLA, TtsRequest,
};
use mock_http::{MockHttp, Reply};
use tokio::sync::watch;

fn smoke_gate(flag: Option<&str>, key: Option<&str>) -> Option<String> {
    if flag != Some("1") {
        return None;
    }
    key.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn summarize_error(error: &Error) -> String {
    match error {
        Error::MissingApiKey => "missing_api_key".into(),
        Error::RequestConfig(_) => "request_config".into(),
        Error::Encode(_) => "encode".into(),
        Error::Transport(err) if err.is_timeout() => "transport timeout".into(),
        Error::Transport(_) => "transport".into(),
        Error::Api(api) => format!("api status {}", api.status),
        Error::Decode(_) => "decode".into(),
        Error::EmptyAudio => "empty_audio".into(),
        Error::Cancelled => "cancelled".into(),
        Error::Exhausted { attempts, source } => {
            format!(
                "exhausted after {attempts} attempts: {}",
                summarize_error(source)
            )
        }
    }
}

fn check_finish_reason(finish_reason: &str) -> Result<(), &'static str> {
    if finish_reason.starts_with("stream_error:") {
        return Err("stream_error");
    }
    if finish_reason.starts_with("decode_error:") {
        return Err("decode_error");
    }
    Ok(())
}

#[test]
fn deepseek_smoke_requires_exact_flag_and_non_empty_api_key() {
    assert_eq!(smoke_gate(None, None), None);
    assert_eq!(smoke_gate(Some("1"), None), None);
    assert_eq!(smoke_gate(Some("1"), Some("   ")), None);
    assert_eq!(smoke_gate(Some(" 1 "), Some("fixture-key")), None);
    assert_eq!(smoke_gate(Some("true"), Some("fixture-key")), None);
    assert_eq!(smoke_gate(Some("0"), Some("fixture-key")), None);
    assert_eq!(
        smoke_gate(Some("1"), Some(" fixture-key ")).as_deref(),
        Some("fixture-key")
    );
}

#[tokio::test]
async fn deepseek_smoke_failure_summaries_never_leak_reflected_credentials() {
    let secret = "synthetic-live-secret";
    let server = MockHttp::start(vec![
        Reply::Json {
            status: 401,
            body: format!(r#"{{"error":{{"message":"invalid key {secret}"}}}}"#),
        },
        Reply::Json {
            status: 200,
            body: format!(r#"{{"choices":[{{"index":"{secret}"}}]}}"#),
        },
        Reply::Json {
            status: 200,
            body: format!(r#"{{"choices":[{{"index":"{secret}"}}]}}"#),
        },
        Reply::Sse {
            chunks: Vec::new(),
            delay_ms: 0,
        },
        Reply::Json {
            status: 403,
            body: format!("denied for {secret}"),
        },
    ]);
    let client = Client::with_options(
        secret.into(),
        format!("http://{}/proxy", server.addr).parse().unwrap(),
        Duration::from_secs(5),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|_| future::ready(()));
    let request = ChatRequest {
        model: MODEL_V41_FLASH.into(),
        messages: vec![Message {
            role: "user".into(),
            content: "ping".into(),
            ..Message::default()
        }],
        ..ChatRequest::default()
    };

    let (_tx, mut cancel) = watch::channel(false);
    let api_summary = summarize_error(&client.chat(&request, &mut cancel).await.unwrap_err());
    assert_eq!(api_summary, "api status 401");
    assert!(!api_summary.contains(secret));

    let decode_summary = summarize_error(&client.chat(&request, &mut cancel).await.unwrap_err());
    assert_eq!(decode_summary, "exhausted after 2 attempts: decode");
    assert!(!decode_summary.contains(secret));

    let (_stream_tx, stream_cancel) = watch::channel(false);
    let mut stream = client.chat_stream(&request, stream_cancel).await.unwrap();
    let mut sentinel = None;
    while let Some(event) = stream.recv().await {
        if let StreamEvent::Done { finish_reason, .. } = event {
            sentinel = Some(check_finish_reason(&finish_reason).unwrap_err());
        }
    }
    let sentinel = sentinel.expect("reopen failure must emit sentinel Done");
    assert_eq!(sentinel, "stream_error");
    assert!(!sentinel.contains(secret));
}

#[tokio::test]
#[ignore = "手动在线冒烟，永不进 CI；需显式设置 SEEK_SMOKE=1 与 DEEPSEEK_API_KEY 后使用 --ignored 运行"]
async fn manual_deepseek_chat_and_stream_smoke() {
    let key = smoke_gate(
        std::env::var("SEEK_SMOKE").ok().as_deref(),
        std::env::var("DEEPSEEK_API_KEY").ok().as_deref(),
    )
    .expect("manual smoke requires SEEK_SMOKE=1 and non-empty DEEPSEEK_API_KEY");

    let client = Client::new(key).unwrap_or_else(|err| {
        panic!(
            "construct DeepSeek client failed: {}",
            summarize_error(&err)
        )
    });
    let request = ChatRequest {
        model: MODEL_V41_FLASH.into(),
        messages: vec![Message {
            role: "user".into(),
            content: "Reply with a single word: ok".into(),
            ..Message::default()
        }],
        max_tokens: 16,
        ..ChatRequest::default()
    };

    let (_tx, mut cancel) = watch::channel(false);
    let response = client
        .chat(&request, &mut cancel)
        .await
        .unwrap_or_else(|err| panic!("live DeepSeek chat failed: {}", summarize_error(&err)));
    assert!(
        !response.choices.is_empty(),
        "live chat response had no choices"
    );
    assert!(
        !response.choices[0].message.content.trim().is_empty(),
        "live chat response returned empty content"
    );
    eprintln!(
        "deepseek_chat_smoke: status=ok content_bytes={}",
        response.choices[0].message.content.len(),
    );

    let (_stream_tx, stream_cancel) = watch::channel(false);
    let mut stream = client
        .chat_stream(&request, stream_cancel)
        .await
        .unwrap_or_else(|err| {
            panic!(
                "live DeepSeek chat_stream open failed: {}",
                summarize_error(&err)
            )
        });
    let mut stream_text = String::new();
    let mut finish = None;
    while let Some(event) = stream.recv().await {
        match event {
            StreamEvent::Delta(delta) => stream_text.push_str(&delta),
            StreamEvent::Done { finish_reason, .. } => {
                check_finish_reason(&finish_reason)
                    .unwrap_or_else(|kind| panic!("live DeepSeek stream failed: {kind}"));
                finish = Some(finish_reason);
            }
            StreamEvent::ReasoningDelta(_) | StreamEvent::ToolCallDelta(_) => {}
        }
    }
    let finish = finish.expect("live DeepSeek stream closed without Done event");
    assert!(
        !finish.trim().is_empty(),
        "live DeepSeek stream ended with empty finish_reason"
    );
    assert!(
        !stream_text.trim().is_empty(),
        "live DeepSeek stream returned empty text"
    );
    eprintln!(
        "deepseek_stream_smoke: status=ok stream_bytes={} finish_present=true",
        stream_text.len(),
    );
}

#[tokio::test]
#[ignore = "手动 DeepSeek 工具端点（Files/ASR/TTS）在线冒烟，永不进 CI；需 SEEK_SMOKE=1 与 DEEPSEEK_API_KEY"]
async fn manual_deepseek_files_asr_tts_smoke() {
    let key = smoke_gate(
        std::env::var("SEEK_SMOKE").ok().as_deref(),
        std::env::var("DEEPSEEK_API_KEY").ok().as_deref(),
    )
    .expect("manual tool smoke requires SEEK_SMOKE=1 and non-empty DEEPSEEK_API_KEY");

    let client = Client::new(key).unwrap_or_else(|err| {
        panic!(
            "construct DeepSeek client failed: {}",
            summarize_error(&err)
        )
    });
    let (_tx, mut cancel) = watch::channel(false);

    // 1. Files upload
    let file = client
        .upload_file(
            &FileUploadRequest {
                filename: "smoke.txt".into(),
                data: b"arbitrate m1.4 manual smoke\n".to_vec(),
                purpose: FILE_PURPOSE_TEXT_RECOGNITION.into(),
            },
            &mut cancel,
        )
        .await
        .unwrap_or_else(|err| {
            panic!(
                "live DeepSeek upload_file failed: {}",
                summarize_error(&err)
            )
        });
    assert!(!file.id.is_empty(), "live upload_file returned empty id");
    assert!(file.bytes > 0, "live upload_file returned zero bytes");
    eprintln!(
        "deepseek_files_smoke: status=ok file_id_len={} file_bytes={} file_pages={}",
        file.id.len(),
        file.bytes,
        file.page_count,
    );

    // 2. TTS synthesis -> 3. ASR round-trip on the synthesized WAV audio
    let audio = client
        .tts(
            &TtsRequest {
                text: "ok".into(),
                voice_id: TTS_VOICE_STELLA.into(),
                format: TTS_AUDIO_WAV.into(),
            },
            &mut cancel,
        )
        .await
        .unwrap_or_else(|err| panic!("live DeepSeek tts failed: {}", summarize_error(&err)));
    assert!(
        audio.len() >= 12 && &audio[..4] == b"RIFF" && &audio[8..12] == b"WAVE",
        "live tts did not return a valid RIFF/WAVE header"
    );
    eprintln!(
        "deepseek_tts_smoke: status=ok format=riff_wave wav_bytes={}",
        audio.len(),
    );

    let transcript = client
        .asr(&audio, &mut cancel)
        .await
        .unwrap_or_else(|err| panic!("live DeepSeek asr failed: {}", summarize_error(&err)));
    assert!(
        transcript.duration_ms > 0,
        "live asr returned non-positive duration"
    );
    assert!(
        !transcript.text.trim().is_empty(),
        "live asr returned empty transcript"
    );
    eprintln!(
        "deepseek_asr_smoke: status=ok duration_ms={} text_bytes={}",
        transcript.duration_ms,
        transcript.text.len(),
    );
}
