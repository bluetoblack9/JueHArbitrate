//! Audio adapters share cancellation and the boundary for untrusted API errors.
use arbitrate_deepseek::{Client, Error, TTS_AUDIO_WAV, TtsRequest};
use arbitrate_tools::cancel::CancelSignal;
use std::sync::OnceLock;
use tokio::sync::watch;

#[derive(Default)]
pub(super) struct AudioClient(OnceLock<Result<Client, String>>);

impl AudioClient {
    fn client(&self) -> Result<&Client, String> {
        self.0
            .get_or_init(|| {
                let key = std::env::var("DEEPSEEK_API_KEY").unwrap_or_default();
                Client::new(key).map_err(safe_error)
            })
            .as_ref()
            .map_err(Clone::clone)
    }
    pub(super) fn with_client(client: Client) -> Self {
        Self(OnceLock::from(Ok(client)))
    }

    pub(super) async fn asr(
        &self,
        cancel: CancelSignal,
        audio: &[u8],
    ) -> Result<(String, i64), String> {
        let client = self.client()?;
        let result = request(
            cancel,
            |mut rx| async move { client.asr(audio, &mut rx).await },
        )
        .await?;
        Ok((result.text, result.duration_ms))
    }

    pub(super) async fn tts(&self, cancel: CancelSignal, text: &str) -> Result<Vec<u8>, String> {
        let client = self.client()?;
        let req = TtsRequest {
            text: text.into(),
            format: TTS_AUDIO_WAV.into(),
            ..Default::default()
        };
        request(
            cancel,
            |mut rx| async move { client.tts(&req, &mut rx).await },
        )
        .await
    }
}

async fn request<T, F>(
    cancel: CancelSignal,
    start: impl FnOnce(watch::Receiver<bool>) -> F,
) -> Result<T, String>
where
    F: Future<Output = Result<T, Error>>,
{
    // Keep the channel open for client retries. Dropping the request on parent
    // cancellation also interrupts response bodies and retry sleeps.
    let (_tx, rx) = watch::channel(false);
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(safe_error(Error::Cancelled)),
        result = start(rx) => result.map_err(safe_error),
    }
}

fn safe_error(error: Error) -> String {
    match error {
        Error::Api(api) => format!("DeepSeek HTTP {}", api.status),
        Error::Exhausted { source, attempts } => {
            format!("{} (after {attempts} attempts)", safe_error(*source))
        }
        Error::Transport(err) if err.is_timeout() => "DeepSeek request timed out".into(),
        Error::Transport(_) => "DeepSeek transport error".into(),
        Error::Decode(_) => "invalid DeepSeek response".into(),
        Error::Encode(_) => "cannot encode audio request".into(),
        Error::MissingApiKey | Error::RequestConfig(_) | Error::EmptyAudio | Error::Cancelled => {
            error.to_string()
        }
    }
}
