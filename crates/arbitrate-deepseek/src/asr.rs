use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use tokio::sync::watch;

use crate::client::{Client, decode_success};
use crate::error::Error;
use crate::wire::WireObject;

const ENDPOINT_ASR: &str = "/v1/tools/asr";

pub const ASR_MAX_BYTES: usize = 8 << 20;
pub const ASR_MAX_SECONDS: u64 = 120;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AsrResponse {
    pub request_id: String,
    pub text: String,
    /// Server-recognized duration in milliseconds, used for billing.
    pub duration_ms: i64,
}

impl Client {
    /// Upload a complete WAV or Ogg clip and return its transcription.
    pub async fn asr(
        &self,
        audio: &[u8],
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<AsrResponse, Error> {
        let filename = audio_filename(audio)?;
        self.retry(cancel, || async {
            let file = Part::bytes(audio.to_vec())
                .file_name(filename)
                .mime_str("application/octet-stream")
                .map_err(|error| Error::RequestConfig(error.without_url().to_string()))?;
            let form = Form::new().part("file", file);
            let response = self.send_multipart_once(ENDPOINT_ASR, form).await?;
            let WireObject(result) =
                decode_success(response, |body| serde_json::from_slice(body)).await?;
            Ok(result)
        })
        .await
    }
}

fn audio_filename(audio: &[u8]) -> Result<&'static str, Error> {
    if audio.is_empty() {
        return Err(Error::RequestConfig("asr audio is empty".into()));
    }
    if audio.len() > ASR_MAX_BYTES {
        return Err(Error::RequestConfig(format!(
            "asr audio must be at most {ASR_MAX_BYTES} bytes, got {}",
            audio.len()
        )));
    }
    if audio.starts_with(b"RIFF") && audio.get(8..12) == Some(b"WAVE".as_slice()) {
        if let Some((data_len, byte_rate)) = wav_duration_parts(&audio[12..])
            && data_len > ASR_MAX_SECONDS * byte_rate
        {
            return Err(Error::RequestConfig(format!(
                "asr audio must be at most {ASR_MAX_SECONDS} seconds"
            )));
        }
        return Ok("audio.wav");
    }
    if audio.starts_with(b"OggS") {
        return Ok("audio.ogg");
    }
    Err(Error::RequestConfig(
        "asr audio must be 16-bit PCM WAV or Ogg Opus (unrecognized magic bytes)".into(),
    ))
}

/// Return the duration as data bytes and bytes per second when both are usable.
fn wav_duration_parts(mut remaining: &[u8]) -> Option<(u64, u64)> {
    let mut byte_rate = 0;
    let mut data_len = 0;
    while let Some((header, payload)) = remaining.split_at_checked(8) {
        let declared = u32::from_le_bytes(header[4..8].try_into().ok()?);
        let size = usize::try_from(declared).ok()?;
        let next = payload.get(size..).and_then(|tail| tail.get(size % 2..));
        match &header[..4] {
            b"data" => {
                data_len = u64::from(declared).min(u64::try_from(payload.len()).ok()?);
            }
            b"fmt " if size >= 12 => {
                next?;
                byte_rate = u64::from(u32::from_le_bytes(payload[8..12].try_into().ok()?));
            }
            _ => {}
        }
        if byte_rate > 0 && data_len > 0 {
            return Some((data_len, byte_rate));
        }

        remaining = next?;
    }
    None
}
