//! Resolve durable document references for an outgoing DeepSeek request.

use std::collections::HashMap;
use std::fmt::Write;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use arbitrate_core::types::{FilePart, Message};
use tokio::sync::{OnceCell, watch};

use crate::files::{FILE_PURPOSE_TEXT_RECOGNITION, FileObject, FileUploadRequest};
use crate::transport::until_cancelled;
use crate::{Client, Error};

pub type FileLoader<'a> = dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync + 'a;
pub type FileClock<'a> = dyn Fn() -> i64 + Send + Sync + 'a;
pub type UploadFuture<'a> = Pin<Box<dyn Future<Output = Result<FileObject, Error>> + Send + 'a>>;

pub trait FileUploader: Send + Sync {
    fn upload<'a>(
        &'a self,
        request: &'a FileUploadRequest,
        cancel: &'a mut watch::Receiver<bool>,
    ) -> UploadFuture<'a>;
}

impl FileUploader for Client {
    fn upload<'a>(
        &'a self,
        request: &'a FileUploadRequest,
        cancel: &'a mut watch::Receiver<bool>,
    ) -> UploadFuture<'a> {
        Box::pin(self.upload_file(request, cancel))
    }
}

#[derive(Clone)]
struct FileRef {
    id: String,
    expires_at: i64,
}

type UploadCache = HashMap<(String, String), Arc<OnceCell<FileRef>>>;

/// In-memory upload cache. Reuse this resolver across turns on the same lane.
pub struct FileResolver<'a> {
    load: Option<&'a FileLoader<'a>>,
    upload: Option<&'a dyn FileUploader>,
    now: Option<&'a FileClock<'a>>,
    cache: Mutex<UploadCache>,
}

impl<'a> FileResolver<'a> {
    pub fn new(
        load: Option<&'a FileLoader<'a>>,
        upload: Option<&'a dyn FileUploader>,
        now: Option<&'a FileClock<'a>>,
    ) -> Self {
        Self {
            load,
            upload,
            now,
            cache: Mutex::new(HashMap::new()),
        }
    }

    async fn materialize(
        &self,
        part: &mut FilePart,
        now: i64,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), String> {
        if part.asset.is_empty() {
            return Err("file part has neither a live file_id nor an asset to re-upload".into());
        }
        let (Some(load), Some(upload)) = (self.load, self.upload) else {
            return Err("no Files API upload path on this lane".into());
        };
        let purpose = if part.purpose.is_empty() {
            FILE_PURPOSE_TEXT_RECOGNITION
        } else {
            &part.purpose
        };
        let file = loop {
            let slot = {
                let mut cache = self
                    .cache
                    .lock()
                    .map_err(|_| "file upload cache unavailable")?;
                let slot = cache
                    .entry((part.asset.clone(), purpose.to_owned()))
                    .or_default();
                if slot
                    .get()
                    .is_some_and(|file| is_expired(file.expires_at, now))
                {
                    *slot = Arc::default();
                }
                Arc::clone(slot)
            };
            let mut upload_cancel = cancel.clone();
            let file = until_cancelled(
                cancel,
                slot.get_or_try_init(|| async {
                    let request = FileUploadRequest {
                        filename: part.asset.clone(),
                        data: load(&part.asset)?,
                        purpose: purpose.to_owned(),
                    };
                    let object = upload
                        .upload(&request, &mut upload_cancel)
                        .await
                        .map_err(|error| error.to_string())?;
                    if object.id.is_empty() {
                        return Err("upload returned no file id".into());
                    }
                    if is_expired(object.expires_at, now) {
                        return Err("upload returned an expired file id".into());
                    }
                    Ok::<_, String>(FileRef {
                        id: object.id,
                        expires_at: object.expires_at,
                    })
                }),
            )
            .await
            .map_err(|_| Error::Cancelled.to_string())??;
            if !is_expired(file.expires_at, now) {
                break file.clone();
            }
        };
        part.file_id.clone_from(&file.id);
        part.expires_at = file.expires_at;
        part.purpose = purpose.to_owned();
        Ok(())
    }
}

fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

fn is_expired(expires_at: i64, now: i64) -> bool {
    expires_at > 0 && now >= expires_at
}

/// Return a request copy, keeping live IDs and annotating unusable attachments in-band.
pub async fn resolve_files(
    messages: &[Message],
    resolver: Option<&FileResolver<'_>>,
    cancel: &mut watch::Receiver<bool>,
) -> Vec<Message> {
    let now = resolver
        .and_then(|resolver| resolver.now)
        .map_or_else(unix_seconds, |clock| clock());
    let mut output = messages.to_vec();
    for message in &mut output {
        for mut part in std::mem::take(&mut message.files) {
            if !part.file_id.is_empty() && !is_expired(part.expires_at, now) {
                message.files.push(part);
                continue;
            }
            let result = match resolver {
                Some(resolver) => resolver.materialize(&mut part, now, cancel).await,
                None => Err("no file resolver wired".into()),
            };
            match result {
                Ok(()) => message.files.push(part),
                Err(reason) => {
                    let name = if part.asset.is_empty() {
                        "?"
                    } else {
                        &part.asset
                    };
                    let _ = write!(message.content, "\n\n[file: {name} — 附件不可用: {reason}]");
                }
            }
        }
    }
    output
}

/// Clear document attachments on a copy, preserving text and other fields.
pub fn without_files(messages: &[Message]) -> Vec<Message> {
    let mut output = messages.to_vec();
    for message in &mut output {
        message.files.clear();
    }
    output
}
