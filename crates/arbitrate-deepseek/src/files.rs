use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use tokio::sync::watch;

use crate::client::{Client, decode_success};
use crate::error::Error;
use crate::wire::WireObject;

const ENDPOINT_FILES: &str = "/files";

pub const FILE_MAX_BYTES: usize = 100 << 20;
pub const FILE_PURPOSE_USER_DATA: &str = "user_data";
pub const FILE_PURPOSE_TEXT_RECOGNITION: &str = "text_recognition";
pub const FILE_PURPOSE_RICH_LAYOUT_RECOGNITION: &str = "rich_layout_recognition";

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct FileObject {
    pub id: String,
    pub object: String,
    pub bytes: i64,
    /// Unix seconds.
    pub created_at: i64,
    pub filename: String,
    pub purpose: String,
    /// Number of parsed pages used for billing.
    pub page_count: i64,
    /// Unix seconds. Zero indicates no advertised expiry.
    pub expires_at: i64,
}

pub struct FileUploadRequest {
    /// Filename including the extension used by the service to recognize the format.
    pub filename: String,
    pub data: Vec<u8>,
    /// One of the `FILE_PURPOSE_*` constants.
    pub purpose: String,
}

impl Client {
    /// Upload a document. For recognition purposes the response includes the completed parse metadata.
    pub async fn upload_file(
        &self,
        request: &FileUploadRequest,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<FileObject, Error> {
        validate_upload(request)?;

        self.retry(cancel, || async {
            let file = Part::bytes(request.data.clone())
                .file_name(request.filename.clone())
                .mime_str("application/octet-stream")
                .map_err(|error| Error::RequestConfig(error.without_url().to_string()))?;
            // The service requires purpose to precede file.
            let form = Form::new()
                .text("purpose", request.purpose.clone())
                .part("file", file);
            let response = self.send_multipart_once(ENDPOINT_FILES, form).await?;
            let WireObject(file) =
                decode_success(response, |body| serde_json::from_slice(body)).await?;
            Ok(file)
        })
        .await
    }
}

fn validate_upload(request: &FileUploadRequest) -> Result<(), Error> {
    if request.filename.is_empty() {
        return Err(Error::RequestConfig("file upload filename is empty".into()));
    }
    if request.data.is_empty() {
        return Err(Error::RequestConfig("file upload data is empty".into()));
    }
    if request.data.len() > FILE_MAX_BYTES {
        return Err(Error::RequestConfig(format!(
            "file upload must be at most 100 MiB, got {} bytes",
            request.data.len()
        )));
    }
    if !matches!(
        request.purpose.as_str(),
        FILE_PURPOSE_USER_DATA
            | FILE_PURPOSE_TEXT_RECOGNITION
            | FILE_PURPOSE_RICH_LAYOUT_RECOGNITION
    ) {
        return Err(Error::RequestConfig(format!(
            "file upload purpose {:?} must be one of {FILE_PURPOSE_USER_DATA}/{FILE_PURPOSE_TEXT_RECOGNITION}/{FILE_PURPOSE_RICH_LAYOUT_RECOGNITION}",
            request.purpose
        )));
    }
    Ok(())
}
