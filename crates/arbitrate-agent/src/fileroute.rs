//! Submit-time routing of document references and eager DeepSeek uploads.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arbitrate_core::{
    cache::Tracker, filerefs::detect_refs_with, paths::Paths, pricing::parse_cost, types::FilePart,
};
use arbitrate_deepseek::{
    Error, FILE_PURPOSE_RICH_LAYOUT_RECOGNITION, FILE_PURPOSE_TEXT_RECOGNITION, FileUploadRequest,
    resolve::FileUploader,
};
use arbitrate_state::assets::{AssetsError, read_doc_source, store_doc};
use arbitrate_tools::callbacks::CostSink;
use arbitrate_tools::cancel::CancelSignal;
use tokio::{sync::watch, task::spawn_blocking};

/// Sends flat API charges to the shared session tracker.
pub struct TrackerCostSink(pub Arc<Tracker>);

impl CostSink for TrackerCostSink {
    fn record_flat_cost(&self, usd: f64) {
        self.0.record_flat_cost(usd);
    }
}

/// Resolves references relative to the session project directory.
#[derive(Clone)]
pub struct Router {
    cwd: PathBuf,
    assets: Option<PathBuf>,
    uploader: Option<Arc<dyn FileUploader>>,
    cost: Option<Arc<dyn CostSink>>,
}

impl Router {
    /// Omit paths for a no-save session and the uploader for a non-DeepSeek lane.
    pub fn new(
        canonical_cwd: PathBuf,
        paths: Option<&Paths>,
        uploader: Option<Arc<dyn FileUploader>>,
        cost: Option<Arc<dyn CostSink>>,
    ) -> Self {
        let assets = paths.map(|paths| paths.project_assets(&canonical_cwd));
        Self {
            cwd: canonical_cwd,
            assets,
            uploader,
            cost,
        }
    }

    /// Preserves the input bytes and appends a marker for each detected reference.
    pub async fn route(&self, cancel: &CancelSignal, text: &str) -> (String, Vec<FilePart>) {
        self.route_into(cancel, text, text.to_owned()).await
    }

    /// Detect documents only in user input. Image annotations in the
    /// outgoing prompt can themselves contain filenames.
    pub async fn route_into(
        &self,
        cancel: &CancelSignal,
        source: &str,
        mut routed: String,
    ) -> (String, Vec<FilePart>) {
        let references = detect_refs_with(source, |literal| {
            std::fs::metadata(self.cwd.join(literal)).is_ok_and(|metadata| metadata.is_file())
        });
        let mut files = Vec::new();
        if !references.is_empty() {
            routed.push('\n');
        }
        for reference in references {
            let source = self.cwd.join(reference.path);
            let name = source
                .file_name()
                .expect("a regular document reference has a basename")
                .to_string_lossy()
                .into_owned();
            let description = match self.route_one(cancel, source, &name, reference.rich).await {
                Ok((description, part)) => {
                    files.push(part);
                    description
                }
                Err(note) => note,
            };
            let _ = write!(routed, "\n[file: {name} — {description}]");
        }
        (routed, files)
    }

    async fn route_one(
        &self,
        cancel: &CancelSignal,
        source: PathBuf,
        name: &str,
        rich: bool,
    ) -> Result<(String, FilePart), String> {
        let uploader = self
            .uploader
            .as_ref()
            .ok_or("文件输入需 DeepSeek 车道（--provider=deepseek）")?;
        let assets = self.assets.as_ref().ok_or("资产库不可用")?.clone();
        if cancel.is_cancelled() {
            return Err(upload_failed(Error::Cancelled));
        }
        let original_name = name.to_owned();
        let copy_cancel = cancel.clone();
        let (asset, data) =
            spawn_blocking(move || copy_document(&source, &assets, &original_name, &copy_cancel))
                .await
                .map_err(|error| reason("读取失败", &error))??;
        let (purpose, kind) = if rich {
            (FILE_PURPOSE_RICH_LAYOUT_RECOGNITION, "rich")
        } else {
            (FILE_PURPOSE_TEXT_RECOGNITION, "text")
        };
        let request = FileUploadRequest {
            filename: name.into(),
            data,
            purpose: purpose.into(),
        };
        let (_keep_open, mut watch) = watch::channel(false);
        let upload = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = uploader.upload(&request, &mut watch) => result,
        }
        .map_err(upload_failed)?;
        if upload.id.is_empty() {
            return Err("上传失败: 响应缺少 file_id".into());
        }
        if let Some(cost) = &self.cost {
            cost.record_flat_cost(parse_cost(upload.page_count));
        }
        let pages = if upload.page_count > 0 {
            format!(" · {} pages", upload.page_count)
        } else {
            String::new()
        };
        let marker = format!("uploaded · {kind}{pages} · {}", upload.id);
        let part = FilePart {
            asset,
            file_id: upload.id,
            expires_at: upload.expires_at,
            purpose: purpose.into(),
        };
        Ok((marker, part))
    }
}

fn copy_document(
    source: &Path,
    assets: &Path,
    name: &str,
    cancel: &CancelSignal,
) -> Result<(String, Vec<u8>), String> {
    let data = read_doc_source(source).map_err(|error| match error {
        AssetsError::Oversize { .. } => "超过单文档 100 MiB 上限".into(),
        error => reason("读取失败", &error),
    })?;
    if cancel.is_cancelled() {
        return Err(upload_failed(Error::Cancelled));
    }
    let asset = store_doc(assets, name, &data).map_err(|error| reason("入库失败", &error))?;
    Ok((asset, data))
}

fn upload_failed(error: Error) -> String {
    reason("上传失败", &error)
}

fn reason(operation: &str, error: &dyn std::fmt::Display) -> String {
    let detail = error.to_string().replace(['\r', '\n'], " ");
    format!("{operation}: {detail}")
}
