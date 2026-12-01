use serde::Serialize;
use tokio::sync::watch;

use crate::client::{Client, with_success_body};
use crate::error::Error;
use crate::han::{TTS_MAX_BILLABLE_CHARS, tts_billable_chars};
use crate::wire::EncodeError;

const ENDPOINT_TTS: &str = "/v1/tools/tts";

/// The published body limit stays above the worst-case JSON encoding
/// allowed by the billing-character limit and the fixed options.
pub const TTS_MAX_BODY_BYTES: usize = 64 << 10;
pub const TTS_VOICE_STELLA: &str = "stella";
pub const TTS_VOICE_TIDE: &str = "tide";
pub const TTS_AUDIO_WAV: &str = "wav";
pub const TTS_AUDIO_PCM: &str = "pcm";

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct TtsRequest {
    /// Text sent verbatim to the server.
    pub text: String,
    /// Empty uses the server default.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub voice_id: String,
    /// Empty uses the server default. PCM is headerless 24 kHz 16-bit mono.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub format: String,
}

impl Client {
    /// Synthesize a complete clip and return its raw audio bytes.
    pub async fn tts(
        &self,
        request: &TtsRequest,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Vec<u8>, Error> {
        validate_tts(request)?;
        let body =
            serde_json::to_vec(request).map_err(|error| Error::Encode(EncodeError::Json(error)))?;
        self.retry(cancel, || async {
            let response = self
                .send_json_once(ENDPOINT_TTS, body.clone().into())
                .await?;
            with_success_body(response, |body| {
                if body.is_empty() {
                    return Err(Error::EmptyAudio);
                }
                Ok(body.to_vec())
            })
            .await
        })
        .await
    }
}

fn validate_tts(request: &TtsRequest) -> Result<(), Error> {
    let count = tts_billable_chars(&request.text);
    if count == 0 {
        return Err(Error::RequestConfig("tts text is empty".into()));
    }
    if count > TTS_MAX_BILLABLE_CHARS {
        return Err(Error::RequestConfig(format!(
            "tts text must be at most {TTS_MAX_BILLABLE_CHARS} billing characters (Han counts twice), got {count}"
        )));
    }
    if !matches!(
        request.voice_id.as_str(),
        "" | TTS_VOICE_STELLA | TTS_VOICE_TIDE
    ) {
        return Err(Error::RequestConfig(format!(
            "tts voice_id must be empty, {TTS_VOICE_STELLA}, or {TTS_VOICE_TIDE}"
        )));
    }
    if !matches!(request.format.as_str(), "" | TTS_AUDIO_WAV | TTS_AUDIO_PCM) {
        return Err(Error::RequestConfig(format!(
            "tts format must be empty, {TTS_AUDIO_WAV}, or {TTS_AUDIO_PCM} (opus is WebSocket-only)"
        )));
    }
    Ok(())
}
