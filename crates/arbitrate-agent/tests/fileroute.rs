#[allow(dead_code)]
mod context_support;

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use arbitrate_agent::fileroute::{Router, TrackerCostSink};
use arbitrate_core::{cache::Tracker, types::FilePart};
use arbitrate_deepseek::resolve::{FileUploader, UploadFuture};
use arbitrate_deepseek::{Error, FileObject, FileUploadRequest};
use arbitrate_state::assets::load_doc_bytes;
use arbitrate_tools::callbacks::CostSink;
use arbitrate_tools::cancel::CancelSource;
use context_support::{MockHttp, Project, Reply, client, json};
use serde_json::json as value;
use tokio::sync::watch;

struct TestUploader<F>(F);

impl<F> FileUploader for TestUploader<F>
where
    F: Fn(&FileUploadRequest) -> Result<FileObject, Error> + Send + Sync,
{
    fn upload<'a>(
        &'a self,
        request: &'a FileUploadRequest,
        _cancel: &'a mut watch::Receiver<bool>,
    ) -> UploadFuture<'a> {
        Box::pin(async { (self.0)(request) })
    }
}

#[derive(Default)]
struct Charges(Mutex<Vec<f64>>);

impl CostSink for Charges {
    fn record_flat_cost(&self, usd: f64) {
        self.0.lock().unwrap().push(usd);
    }
}

#[tokio::test]
async fn route_stores_then_uploads_and_charges_returned_pages() {
    let project = Project::new();
    project.write("alpha.pdf", b"abc");
    project.write("beta.pptx", b"hello");
    let assets = project.paths.project_assets(&project.cwd);
    let expected = [
        (
            "alpha.pdf",
            "text_recognition",
            b"abc".as_slice(),
            "ba7816bf8f01.pdf",
            "file-alpha",
            2,
        ),
        (
            "beta.pptx",
            "rich_layout_recognition",
            b"hello".as_slice(),
            "2cf24dba5fb0.pptx",
            "file-beta",
            5,
        ),
    ];
    let call_count = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&call_count);
    let uploader = TestUploader(move |request: &FileUploadRequest| {
        let (name, purpose, bytes, asset, id, page_count) =
            expected[calls.fetch_add(1, Ordering::SeqCst)];
        assert_eq!(request.filename, name);
        assert_eq!(request.purpose, purpose);
        assert_eq!(request.data, bytes);
        assert_eq!(load_doc_bytes(&assets, asset).unwrap(), request.data);
        Ok(FileObject {
            id: id.into(),
            page_count,
            expires_at: 500,
            ..FileObject::default()
        })
    });
    let tracker = Arc::new(Tracker::new());
    let router = Router::new(
        project.cwd.clone(),
        Some(&project.paths),
        Some(Arc::new(uploader)),
        Some(Arc::new(TrackerCostSink(tracker.clone()))),
    );
    let (_source, cancel) = CancelSource::new();
    let text = " Examine @alpha.pdf, @rich:beta.pptx then @rich:alpha.pdf and beta.pptx.\n";
    let (routed, parts) = router.route(&cancel, text).await;
    assert_eq!(
        routed,
        format!(
            "{text}\n\n[file: alpha.pdf — uploaded · text · 2 pages · file-alpha]\n[file: beta.pptx — uploaded · rich · 5 pages · file-beta]"
        )
    );
    assert_eq!(call_count.load(Ordering::SeqCst), 2);
    for (part, (_, purpose, _, asset, id, _)) in parts.iter().zip(expected) {
        assert_eq!(
            part,
            &FilePart {
                asset: asset.into(),
                file_id: id.into(),
                expires_at: 500,
                purpose: purpose.into()
            }
        );
    }
    assert_eq!(parts.len(), 2);
    assert!((tracker.cumulative_cost() - 0.001575).abs() < 1e-14);
}

#[tokio::test]
async fn files_multipart_contract() {
    let project = Project::new();
    project.write("layout.doc", b"layout document payload");
    let server = MockHttp::start(vec![json(
        200,
        value!({
            "id":"live-file","object":"file","bytes":23,"filename":"returned-name.doc",
            "purpose":"rich_layout_recognition","created_at":999,"expires_at":1000,"page_count":3
        }),
    )]);
    let router = Router::new(
        project.cwd.clone(),
        Some(&project.paths),
        Some(Arc::new(client(&server))),
        None,
    );
    let (_source, cancel) = CancelSource::new();
    let (text, parts) = router.route(&cancel, "@rich:layout.doc").await;
    assert_eq!(
        text,
        "@rich:layout.doc\n\n[file: layout.doc — uploaded · rich · 3 pages · live-file]"
    );
    assert_eq!(parts[0].file_id, "live-file");
    assert_eq!(parts[0].expires_at, 1000);
    assert_eq!(parts[0].purpose, "rich_layout_recognition");
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/files");
    let body = &requests[0].body;
    let purpose = body
        .find("name=\"purpose\"\r\n\r\nrich_layout_recognition")
        .unwrap();
    let file = body.find("name=\"file\"; filename=\"layout.doc\"").unwrap();
    assert!(purpose < file);
    assert!(body.contains("\r\n\r\nlayout document payload\r\n"));
}

#[tokio::test]
async fn unrouted_documents_never_write_or_upload() {
    let project = Project::new();
    project.write("actual.pdf", b"before");
    project.write("notes.md", b"not a document");
    fs::create_dir(project.cwd.join("directory.pdf")).unwrap();
    let charges = Arc::new(Charges::default());
    let (_source, cancel) = CancelSource::new();
    let server = MockHttp::start(vec![]);
    let router = Router::new(
        project.cwd.clone(),
        None,
        Some(Arc::new(client(&server))),
        Some(charges.clone()),
    );
    let no_reference = "   directory.pdf @missing.pdf @notes.md https://example.invalid/a.pdf";
    assert_eq!(
        router.route(&cancel, no_reference).await,
        (no_reference.to_string(), vec![])
    );
    assert_eq!(
        router.route(&cancel, "@actual.pdf").await,
        (
            "@actual.pdf\n\n[file: actual.pdf — 资产库不可用]".into(),
            vec![]
        )
    );
    let generic_lane = Router::new(
        project.cwd.clone(),
        Some(&project.paths),
        None,
        Some(charges.clone()),
    );
    assert_eq!(
        generic_lane.route(&cancel, "@actual.pdf").await,
        (
            "@actual.pdf\n\n[file: actual.pdf — 文件输入需 DeepSeek 车道（--provider=deepseek）]"
                .into(),
            vec![]
        )
    );
    assert!(server.requests.lock().unwrap().is_empty());
    assert!(!project.paths.root().exists());
    assert_eq!(fs::read(project.cwd.join("actual.pdf")).unwrap(), b"before");
    assert_eq!(fs::read_dir(&project.cwd).unwrap().count(), 3);
    assert!(charges.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn oversized_document_degrades_and_exact_limit_is_uploaded() {
    let project = Project::new();
    const MAX: u64 = 100 * 1024 * 1024;
    for (name, bytes) in [("above.pdf", MAX + 1), ("exact.pdf", MAX)] {
        fs::File::create(project.cwd.join(name))
            .unwrap()
            .set_len(bytes)
            .unwrap();
    }
    let upload = TestUploader(|request: &FileUploadRequest| {
        assert_eq!(request.filename, "exact.pdf");
        assert_eq!(request.data.len() as u64, MAX);
        Ok(FileObject {
            id: "exact-file".into(),
            ..FileObject::default()
        })
    });
    let router = Router::new(
        project.cwd.clone(),
        Some(&project.paths),
        Some(Arc::new(upload)),
        None,
    );
    let (_source, cancel) = CancelSource::new();
    let (text, files) = router.route(&cancel, "@above.pdf @exact.pdf").await;
    assert_eq!(
        text,
        "@above.pdf @exact.pdf\n\n[file: above.pdf — 超过单文档 100 MiB 上限]\n[file: exact.pdf — uploaded · text · exact-file]"
    );
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].file_id, "exact-file");
    assert_eq!(project.stored().len(), 1);
}

#[tokio::test]
async fn document_degradation_preserves_text_and_side_effect_limits() {
    let project = Project::new();
    project.write("first.pdf", b"abc");
    project.write("vanishing.pdf", b"def");
    project.write("zero.pdf", b"ghi");
    let vapor = project.cwd.join("vanishing.pdf");
    let uploader =
        TestUploader(
            move |request: &FileUploadRequest| match request.filename.as_str() {
                "first.pdf" => {
                    fs::remove_file(&vapor).unwrap();
                    Err(Error::RequestConfig("fixture upload failure".into()))
                }
                "zero.pdf" => Ok(FileObject {
                    id: "zero-page".into(),
                    page_count: -1,
                    ..FileObject::default()
                }),
                other => panic!("unexpected upload: {other}"),
            },
        );
    let charges = Arc::new(Charges::default());
    let router = Router::new(
        project.cwd.clone(),
        Some(&project.paths),
        Some(Arc::new(uploader)),
        Some(charges.clone()),
    );
    let (_source, cancel) = CancelSource::new();
    let input = "Keep @first.pdf @vanishing.pdf @zero.pdf";
    let (text, parts) = router.route(&cancel, input).await;
    let mut lines = text
        .strip_prefix(input)
        .unwrap()
        .trim_start_matches('\n')
        .lines();
    assert!(
        lines
            .next()
            .unwrap()
            .starts_with("[file: first.pdf — 上传失败: ")
    );
    assert!(
        lines
            .next()
            .unwrap()
            .starts_with("[file: vanishing.pdf — 读取失败: ")
    );
    assert_eq!(
        lines.next(),
        Some("[file: zero.pdf — uploaded · text · zero-page]")
    );
    assert!(lines.next().is_none());
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].file_id, "zero-page");
    assert_eq!(
        load_doc_bytes(
            &project.paths.project_assets(&project.cwd),
            "ba7816bf8f01.pdf"
        )
        .unwrap(),
        b"abc"
    );
    assert_eq!(project.stored().len(), 2);
    assert_eq!(charges.0.lock().unwrap().iter().sum::<f64>(), 0.0);
}

#[tokio::test]
async fn asset_store_failure_prevents_upload() {
    let project = Project::new();
    project.write("actual.pdf", b"before");
    fs::write(project.paths.root(), b"blocking preexisting file").unwrap();
    let server = MockHttp::start(vec![]);
    let router = Router::new(
        project.cwd.clone(),
        Some(&project.paths),
        Some(Arc::new(client(&server))),
        None,
    );
    let (_source, cancel) = CancelSource::new();
    let (text, files) = router.route(&cancel, "@actual.pdf").await;
    assert!(text.starts_with("@actual.pdf\n\n[file: actual.pdf — 入库失败: "));
    assert!(files.is_empty());
    assert!(server.requests.lock().unwrap().is_empty());
    assert_eq!(
        fs::read(project.paths.root()).unwrap(),
        b"blocking preexisting file"
    );
}

#[tokio::test]
async fn cancelling_upload_keeps_local_copy_without_billing() {
    let project = Project::new();
    project.write("actual.pdf", b"abc");
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let server = MockHttp::start(vec![Reply::PausedHeaders {
        release: release.clone(),
    }]);
    let charges = Arc::new(Charges::default());
    let router = Router::new(
        project.cwd.clone(),
        Some(&project.paths),
        Some(Arc::new(client(&server))),
        Some(charges.clone()),
    );
    let (source, cancel) = CancelSource::new();
    let routing = tokio::spawn(async move { router.route(&cancel, "@actual.pdf").await });
    let started = tokio::time::timeout(Duration::from_secs(2), async {
        while server.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    source.cancel();
    let routed = tokio::time::timeout(Duration::from_secs(2), routing).await;
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    started.expect("upload started");
    let (text, parts) = routed.expect("upload cancelled").unwrap();
    assert!(text.starts_with("@actual.pdf\n\n[file: actual.pdf — 上传失败: "));
    assert!(parts.is_empty());
    assert_eq!(project.stored(), ["ba7816bf8f01.pdf"]);
    assert!(charges.0.lock().unwrap().is_empty());
}
