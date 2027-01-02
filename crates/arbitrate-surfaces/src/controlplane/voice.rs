//! Push-to-talk uploads hosted by Web, with a separate conversation per device.

use arbitrate_deepseek::{ASR_MAX_BYTES, Client};
use arbitrate_tools::cancel::CancelSignal;
use http::{Request, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;

use super::{
    BoxFuture, ConvID, Frontend, FrontendError, Inbound, Reply, WebFrontend, audio::AudioClient,
    web_stream::WebPush,
};

const QUEUE_DEPTH: usize = 4;
const DEVICE_CAPACITY: usize = 1024;

pub trait VoiceAsr: Send + Sync {
    /// Return a transcript and audio duration in milliseconds. Errors must be
    /// safe to show on the recording page and in service diagnostics.
    fn transcribe<'a>(
        &'a self,
        cancel: CancelSignal,
        audio: &'a [u8],
    ) -> BoxFuture<'a, Result<(String, i64), String>>;
}

/// The default adapter reports client initialization errors on the first upload.
#[derive(Default)]
pub struct DeepSeekVoiceAsr(AudioClient);

impl DeepSeekVoiceAsr {
    pub fn with_client(client: Client) -> Self {
        Self(AudioClient::with_client(client))
    }
}

impl VoiceAsr for DeepSeekVoiceAsr {
    fn transcribe<'a>(
        &'a self,
        cancel: CancelSignal,
        audio: &'a [u8],
    ) -> BoxFuture<'a, Result<(String, i64), String>> {
        Box::pin(self.0.asr(cancel, audio))
    }
}

struct Upload {
    device: String,
    event: String,
    page: ConvID,
    audio: Vec<u8>,
}

struct Attachment {
    push: WebPush,
    uploads: Mutex<Option<mpsc::Receiver<Upload>>>,
}

pub struct VoiceFrontend {
    asr: Arc<dyn VoiceAsr>,
    attachment: Option<Attachment>,
    devices: Mutex<HashMap<String, ConvID>>,
}

impl VoiceFrontend {
    pub fn new(asr: Arc<dyn VoiceAsr>) -> Self {
        Self {
            asr,
            attachment: None,
            devices: Mutex::default(),
        }
    }

    /// Mount the upload endpoint before sharing or running Web.
    pub fn attach(&mut self, web: &mut WebFrontend) -> Result<(), FrontendError> {
        if self.attachment.is_some() {
            return Err("voice: web frontend already attached".into());
        }
        let (tx, rx) = mpsc::channel(QUEUE_DEPTH);
        web.mount_voice(move |request| accept_upload(request, tx.clone()))?;
        self.attachment = Some(Attachment {
            push: web.push_handle(),
            uploads: Mutex::new(Some(rx)),
        });
        Ok(())
    }

    async fn receive(
        &self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<Inbound>,
    ) -> Result<(), FrontendError> {
        let attachment = self.attachment.as_ref().ok_or_else(|| {
            FrontendError(
                "voice: no web frontend attached (start with --frontend=web --frontend=voice)"
                    .into(),
            )
        })?;
        let mut uploads = attachment
            .uploads
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()
            .ok_or_else(|| FrontendError("voice: frontend already run".into()))?;
        loop {
            let upload = tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                upload = uploads.recv() => upload,
            };
            let Some(upload) = upload else {
                break;
            };
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                result = self.asr.transcribe(cancel.clone(), &upload.audio) => result,
            };
            if cancel.is_cancelled() {
                break;
            }
            let (text, duration_ms) = match result {
                Ok(value) => value,
                Err(reason) => {
                    eprintln!(
                        "controlplane: voice: event {} ASR failed: {reason}",
                        upload.event
                    );
                    attachment
                        .push
                        .voice_error(&upload.page, &format!("语音识别失败：{reason}"));
                    continue;
                }
            };
            eprintln!(
                "controlplane: voice: event {} duration_ms={duration_ms} chars={}",
                upload.event,
                text.chars().count()
            );
            if text.trim().is_empty() {
                attachment
                    .push
                    .voice_error(&upload.page, "（未识别到语音内容）");
                continue;
            }

            // Register and echo before the router can handle the inbound message.
            {
                let mut devices = self.devices.lock().unwrap_or_else(|err| err.into_inner());
                if devices.len() >= DEVICE_CAPACITY {
                    devices.clear();
                }
                devices.insert(upload.device.clone(), upload.page.clone());
            }
            attachment.push.voice(&upload.page, &text);
            let message = Inbound {
                conv: ConvID::new("voice", &upload.device).expect("validated device ID"),
                text,
                sender: upload.device,
                event_id: upload.event,
                direct_at: true,
            };
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                result = inbound.send(message) => {
                    if result.is_err() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

impl Frontend for VoiceFrontend {
    fn name(&self) -> &str {
        "voice"
    }

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<Inbound>,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(self.receive(cancel, inbound))
    }

    fn send<'a>(
        &'a self,
        _: CancelSignal,
        conv: &'a ConvID,
        reply: Reply,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            if let Some(attachment) = &self.attachment {
                let page = self
                    .devices
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .get(conv.native())
                    .cloned();
                if let Some(page) = page {
                    attachment.push.reply(&page, &reply.text);
                }
            }
            Ok(())
        })
    }
}

type Failure = (StatusCode, String);

async fn accept_upload(
    request: Request<Incoming>,
    tx: mpsc::Sender<Upload>,
) -> (StatusCode, Value) {
    match read_upload(request).await {
        Ok(upload) => {
            let event = upload.event.clone();
            match tx.try_send(upload) {
                Ok(()) => (StatusCode::ACCEPTED, json!({"ok":true,"event":event})),
                Err(mpsc::error::TrySendError::Full(_)) => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"error":"voice queue full, try again"}),
                ),
                Err(mpsc::error::TrySendError::Closed(_)) => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"error":"voice queue closed"}),
                ),
            }
        }
        Err((status, reason)) => (status, json!({"error":reason})),
    }
}

async fn read_upload(request: Request<Incoming>) -> Result<Upload, Failure> {
    let native = |header| {
        request
            .headers()
            .get(header)
            .and_then(|value| value.to_str().ok())
            .filter(|value| WebFrontend::valid_native(value))
            .map(str::to_owned)
            .ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("missing/invalid {header}: expected 1–64 chars of [A-Za-z0-9._-]"),
                )
            })
    };
    let device = native("X-Seek-Device")?;
    let event = native("X-Seek-Voice-Event")?;
    let page =
        WebFrontend::conversation(&request).map_err(|reason| (StatusCode::BAD_REQUEST, reason))?;
    let mut body = request.into_body();
    let mut audio = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame
            .map_err(|_| (StatusCode::BAD_REQUEST, "could not read body".into()))?
            .into_data()
        else {
            continue;
        };
        if data.len() > ASR_MAX_BYTES - audio.len() {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "audio must be ≤8 MiB".into()));
        }
        audio.extend_from_slice(&data);
    }
    if audio.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "audio is empty".into()));
    }
    if !(audio.starts_with(b"OggS")
        || audio.starts_with(b"RIFF") && audio.get(8..12) == Some(b"WAVE"))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "audio must be 16-bit PCM WAV or Ogg Opus".into(),
        ));
    }
    Ok(Upload {
        device,
        event,
        page,
        audio,
    })
}
