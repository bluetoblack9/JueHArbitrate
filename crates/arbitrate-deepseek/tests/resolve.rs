use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use arbitrate_core::types::{FilePart, ImagePart, Message};
use arbitrate_deepseek::Error;
use arbitrate_deepseek::files::{FILE_PURPOSE_TEXT_RECOGNITION, FileObject, FileUploadRequest};
use arbitrate_deepseek::resolve::{
    FileResolver, FileUploader, UploadFuture, resolve_files, without_files,
};
use tokio::sync::watch;

struct Uploader(AtomicUsize);

impl FileUploader for Uploader {
    fn upload<'a>(
        &'a self,
        request: &'a FileUploadRequest,
        _: &'a mut watch::Receiver<bool>,
    ) -> UploadFuture<'a> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            let number = self.0.fetch_add(1, Ordering::Relaxed) + 1;
            assert_eq!(request.filename, "scan.pdf");
            assert_eq!(request.data, b"doc");
            assert_eq!(
                request.purpose,
                if number == 3 {
                    "rich_layout_recognition"
                } else {
                    FILE_PURPOSE_TEXT_RECOGNITION
                }
            );
            Ok(FileObject {
                id: format!("file-{number}"),
                expires_at: if number == 1 { 50 } else { 0 },
                purpose: "unused-server-value".into(),
                ..FileObject::default()
            })
        })
    }
}

fn history(purpose: &str) -> Vec<Message> {
    vec![Message {
        content: "read".into(),
        files: vec![FilePart {
            asset: "scan.pdf".into(),
            file_id: "expired".into(),
            expires_at: 10,
            purpose: purpose.into(),
        }],
        ..Message::default()
    }]
}

#[tokio::test]
async fn resolves_expired_and_coalesces_concurrent_uploads_by_asset_and_purpose() {
    let uploader = Uploader(AtomicUsize::new(0));
    let time = AtomicI64::new(10);
    let now = || time.load(Ordering::Relaxed);
    let load = |_: &str| Ok(b"doc".to_vec());
    let resolver = FileResolver::new(Some(&load), Some(&uploader), Some(&now));
    let input = history("");
    let alias = history(FILE_PURPOSE_TEXT_RECOGNITION);
    let (_tx, mut cancel) = watch::channel(false);
    let mut other = cancel.clone();
    let (first, second) = tokio::join!(
        resolve_files(&input, Some(&resolver), &mut cancel),
        resolve_files(&alias, Some(&resolver), &mut other),
    );
    let file = &first[0].files[0];
    assert_eq!(first, second);
    assert_eq!(file.file_id, "file-1");
    assert_eq!(file.expires_at, 50);
    assert_eq!(file.purpose, FILE_PURPOSE_TEXT_RECOGNITION);
    assert_eq!(input, history(""));
    assert_eq!(uploader.0.load(Ordering::Relaxed), 1);

    let mut duplicate = input[0].clone();
    duplicate.files.push(input[0].files[0].clone());
    let repeated =
        resolve_files(&[duplicate, input[0].clone()], Some(&resolver), &mut cancel).await;
    assert!(
        repeated
            .iter()
            .flat_map(|message| &message.files)
            .all(|file| file.file_id == "file-1")
    );
    assert_eq!(uploader.0.load(Ordering::Relaxed), 1);

    let mut live = input.clone();
    live[0].files[0].file_id = "explicit".into();
    live[0].files[0].expires_at = 11;
    assert_eq!(
        resolve_files(&live, Some(&resolver), &mut cancel).await,
        live
    );

    time.store(50, Ordering::Relaxed);
    let refreshed = resolve_files(&input, Some(&resolver), &mut cancel).await;
    assert_eq!(refreshed[0].files[0].file_id, "file-2");
    let rich = resolve_files(
        &history("rich_layout_recognition"),
        Some(&resolver),
        &mut cancel,
    )
    .await;
    assert_eq!(rich[0].files[0].file_id, "file-3");
}

#[tokio::test]
async fn missing_resolver_keeps_live_ids_and_annotates_missing_parts() {
    let mut input = history("");
    input[0].images.push(ImagePart {
        url: "https://fixture.invalid/keep.png".into(),
        ..ImagePart::default()
    });
    input[0].files.push(FilePart {
        file_id: "permanent".into(),
        ..FilePart::default()
    });
    let (_tx, mut cancel) = watch::channel(false);
    let output = resolve_files(&input, None, &mut cancel).await;
    assert_eq!(output[0].files, input[0].files[1..]);
    assert_eq!(
        output[0].content,
        "read\n\n[file: scan.pdf — 附件不可用: no file resolver wired]"
    );
    assert_eq!(without_files(&output)[0].content, output[0].content);
    assert!(without_files(&output)[0].files.is_empty());
    assert_eq!(without_files(&output)[0].images, input[0].images);
    assert_eq!(input[0].files.len(), 2);
}

struct FailingUploader(AtomicUsize);

impl FileUploader for FailingUploader {
    fn upload<'a>(
        &'a self,
        _: &'a FileUploadRequest,
        _: &'a mut watch::Receiver<bool>,
    ) -> UploadFuture<'a> {
        Box::pin(async move {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                return Err(Error::RequestConfig("fixture failure".into()));
            }
            Ok(FileObject {
                id: "recovered".into(),
                ..FileObject::default()
            })
        })
    }
}

#[tokio::test]
async fn failed_upload_leaves_note_and_does_not_poison_cache() {
    let uploader = FailingUploader(AtomicUsize::new(0));
    let load = |_: &str| Ok(b"doc".to_vec());
    let resolver = FileResolver::new(Some(&load), Some(&uploader), Some(&|| 10));
    let (_tx, mut cancel) = watch::channel(false);
    let input = history("");
    let failed = resolve_files(&input, Some(&resolver), &mut cancel).await;
    assert!(failed[0].files.is_empty());
    assert!(
        failed[0]
            .content
            .contains("附件不可用: deepseek: request configuration: fixture failure")
    );
    let recovered = resolve_files(&input, Some(&resolver), &mut cancel).await;
    assert_eq!(recovered[0].files[0].file_id, "recovered");
    assert_eq!(recovered[0].content, "read");
}

struct PendingUploader {
    started: tokio::sync::Notify,
    finish: tokio::sync::Notify,
}

impl FileUploader for PendingUploader {
    fn upload<'a>(
        &'a self,
        _: &'a FileUploadRequest,
        _: &'a mut watch::Receiver<bool>,
    ) -> UploadFuture<'a> {
        Box::pin(async move {
            self.started.notify_one();
            self.finish.notified().await;
            Ok(FileObject {
                id: "shared".into(),
                ..FileObject::default()
            })
        })
    }
}

#[tokio::test]
async fn cancelling_a_waiter_leaves_the_shared_upload_running() {
    let uploader = PendingUploader {
        started: tokio::sync::Notify::new(),
        finish: tokio::sync::Notify::new(),
    };
    let load = |_: &str| Ok(b"doc".to_vec());
    let resolver = FileResolver::new(Some(&load), Some(&uploader), Some(&|| 10));
    let input = history("");
    let (_owner_tx, mut owner_cancel) = watch::channel(false);
    let (waiter_tx, mut waiter_cancel) = watch::channel(false);

    let (owner, ()) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(
            resolve_files(&input, Some(&resolver), &mut owner_cancel),
            async {
                uploader.started.notified().await;
                let waiter = resolve_files(&input, Some(&resolver), &mut waiter_cancel);
                tokio::pin!(waiter);
                tokio::select! {
                    biased;
                    _ = &mut waiter => panic!("waiter finished before upload"),
                    () = tokio::task::yield_now() => {}
                }
                waiter_tx.send(true).unwrap();
                let cancelled = waiter.await;
                assert!(cancelled[0].files.is_empty());
                assert!(cancelled[0].content.contains("request cancelled"));
                uploader.finish.notify_one();
            }
        )
    })
    .await
    .expect("cancellation should release the waiter");
    assert_eq!(owner[0].files[0].file_id, "shared");
}

struct ExpiringUploader {
    pending: PendingUploader,
    calls: AtomicUsize,
}

impl FileUploader for ExpiringUploader {
    fn upload<'a>(
        &'a self,
        request: &'a FileUploadRequest,
        cancel: &'a mut watch::Receiver<bool>,
    ) -> UploadFuture<'a> {
        Box::pin(async move {
            if self.calls.fetch_add(1, Ordering::Relaxed) == 0 {
                let mut response = self.pending.upload(request, cancel).await?;
                response.expires_at = 11;
                Ok(response)
            } else {
                Ok(FileObject {
                    id: "fresh".into(),
                    ..FileObject::default()
                })
            }
        })
    }
}

#[tokio::test]
async fn waiter_refreshes_an_id_expired_at_its_clock_snapshot() {
    let uploader = ExpiringUploader {
        pending: PendingUploader {
            started: tokio::sync::Notify::new(),
            finish: tokio::sync::Notify::new(),
        },
        calls: AtomicUsize::new(0),
    };
    let time = AtomicI64::new(10);
    let now = || time.load(Ordering::Relaxed);
    let load = |_: &str| Ok(b"doc".to_vec());
    let resolver = FileResolver::new(Some(&load), Some(&uploader), Some(&now));
    let input = history("");
    let (_tx, mut first_cancel) = watch::channel(false);
    let mut second_cancel = first_cancel.clone();
    let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(
            resolve_files(&input, Some(&resolver), &mut first_cancel),
            async {
                uploader.pending.started.notified().await;
                time.store(11, Ordering::Relaxed);
                let second = resolve_files(&input, Some(&resolver), &mut second_cancel);
                tokio::pin!(second);
                tokio::select! {
                    biased;
                    _ = &mut second => panic!("waiter finished before upload"),
                    () = tokio::task::yield_now() => {}
                }
                uploader.pending.finish.notify_one();
                second.await
            }
        )
    })
    .await
    .expect("refresh should complete");
    assert_eq!(first[0].files[0].file_id, "shared");
    assert_eq!(second[0].files[0].file_id, "fresh");
    assert_eq!(uploader.calls.load(Ordering::Relaxed), 2);
}

#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

#[allow(dead_code)]
#[path = "../../../tests/support/provider_messages.rs"]
mod provider_messages;

#[tokio::test]
async fn resolved_history_sends_the_same_file_id_to_chat_and_chat_stream() {
    use arbitrate_deepseek::wire::ChatRequest;
    use arbitrate_deepseek::{Client, resolve_images, strip_reasoning_content};
    use mock_http::{MockHttp, Reply};

    let server = MockHttp::start(vec![
        Reply::Json {
            status: 201,
            body: r#"{"id":"file-resolved","expires_at":20}"#.into(),
        },
        Reply::Json {
            status: 200,
            body: r#"{"choices":[{"message":{"role":"assistant","content":"ok"}}]}"#.into(),
        },
        Reply::Sse {
            chunks: vec![
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n".into(),
            ],
            delay_ms: 0,
        },
    ]);
    let client = Client::with_options(
        "fixture-key".into(),
        format!("http://{}", server.addr).parse().unwrap(),
        std::time::Duration::from_secs(2),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap();
    let load = |asset: &str| {
        assert_eq!(asset, "doc.pdf");
        Ok(b"fixture".to_vec())
    };
    let resolver = FileResolver::new(Some(&load), Some(&client), Some(&|| 10));
    let input = provider_messages::sample_turn();
    let messages = resolve_images(
        &strip_reasoning_content(&input),
        Some(&|name| Ok(format!("https://fixture.invalid/{name}"))),
    );
    let (_tx, mut cancel) = watch::channel(false);
    let chat = ChatRequest {
        model: "deepseek-flash".into(),
        messages: resolve_files(&messages, Some(&resolver), &mut cancel).await,
        ..ChatRequest::default()
    };
    assert_eq!(
        client.chat(&chat, &mut cancel).await.unwrap().choices[0]
            .message
            .content,
        "ok"
    );
    let stream = ChatRequest {
        messages: resolve_files(&messages, Some(&resolver), &mut cancel).await,
        ..chat
    };
    let mut events = client.chat_stream(&stream, cancel).await.unwrap();
    while events.recv().await.is_some() {}
    let requests = server.requests.lock().unwrap();
    let paths: Vec<_> = requests.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(paths, ["/files", "/chat/completions", "/chat/completions"]);
    for sent in &requests[1..] {
        let body: serde_json::Value = serde_json::from_slice(&sent.raw_body).unwrap();
        assert_eq!(
            body["messages"][0]["content"],
            serde_json::json!([
                {"type":"text","text":"资料"},
                {"type":"image_url","image_url":{"url":"https://fixture.invalid/one.png"}},
                {"type":"image_url","image_url":{"url":"https://fixture.invalid/two.png"}},
                {"type":"file","file_id":"file-resolved"}
            ])
        );
        assert_eq!(
            body["messages"][1]["reasoning_content"],
            "inspect the document"
        );
        assert_eq!(body["messages"][2]["tool_call_id"], "call-1");
    }
    assert_eq!(input, provider_messages::sample_turn());
}

#[tokio::test]
async fn a_pending_upload_does_not_block_another_purpose() {
    let uploader = ExpiringUploader {
        pending: PendingUploader {
            started: tokio::sync::Notify::new(),
            finish: tokio::sync::Notify::new(),
        },
        calls: AtomicUsize::new(0),
    };
    let load = |_: &str| Ok(b"doc".to_vec());
    let resolver = FileResolver::new(Some(&load), Some(&uploader), Some(&|| 10));
    let input = history("");
    let rich = history("rich_layout_recognition");
    let (_tx, mut cancel) = watch::channel(false);
    let mut second_cancel = cancel.clone();
    let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(resolve_files(&input, Some(&resolver), &mut cancel), async {
            uploader.pending.started.notified().await;
            let result = resolve_files(&rich, Some(&resolver), &mut second_cancel).await;
            uploader.pending.finish.notify_one();
            result
        },)
    })
    .await
    .expect("the independent purpose should not wait on the first upload");
    assert_eq!(first[0].files[0].file_id, "shared");
    assert_eq!(second[0].files[0].file_id, "fresh");
}

struct FixedResponse(&'static str, i64);

impl FileUploader for FixedResponse {
    fn upload<'a>(
        &'a self,
        _: &'a FileUploadRequest,
        _: &'a mut watch::Receiver<bool>,
    ) -> UploadFuture<'a> {
        Box::pin(std::future::ready(Ok(FileObject {
            id: self.0.into(),
            expires_at: self.1,
            ..FileObject::default()
        })))
    }
}

#[tokio::test]
async fn unusable_file_references_are_removed_with_ordered_notes() {
    let load = |_: &str| Ok(b"doc".to_vec());
    let fail_load = |_: &str| Err("fixture missing".into());
    let clock = || 10;
    let empty_id = FixedResponse("", 0);
    let expired_id = FixedResponse("expired", 10);
    let input = history("");
    let (_tx, mut cancel) = watch::channel(false);
    let cases = [
        (
            FileResolver::new(None, Some(&empty_id), Some(&clock)),
            "no Files API upload path on this lane",
        ),
        (
            FileResolver::new(Some(&load), None, Some(&clock)),
            "no Files API upload path on this lane",
        ),
        (
            FileResolver::new(Some(&fail_load), Some(&empty_id), Some(&clock)),
            "fixture missing",
        ),
        (
            FileResolver::new(Some(&load), Some(&empty_id), Some(&clock)),
            "upload returned no file id",
        ),
        (
            FileResolver::new(Some(&load), Some(&expired_id), Some(&clock)),
            "upload returned an expired file id",
        ),
    ];
    for (resolver, message) in cases {
        let output = resolve_files(&input, Some(&resolver), &mut cancel).await;
        assert!(output[0].files.is_empty());
        assert_eq!(
            output[0].content,
            format!("read\n\n[file: scan.pdf — 附件不可用: {message}]")
        );
    }

    let mut input = input;
    input[0].files.insert(0, FilePart::default());
    let resolver = FileResolver::new(Some(&load), Some(&empty_id), Some(&clock));
    let output = resolve_files(&input, Some(&resolver), &mut cancel).await;
    assert_eq!(
        output[0].content,
        "read\n\n[file: ? — 附件不可用: file part has neither a live file_id nor an asset to re-upload]\n\n[file: scan.pdf — 附件不可用: upload returned no file id]"
    );
}

#[tokio::test]
async fn owner_cancellation_releases_the_same_key_for_another_caller() {
    let uploader = ExpiringUploader {
        pending: PendingUploader {
            started: tokio::sync::Notify::new(),
            finish: tokio::sync::Notify::new(),
        },
        calls: AtomicUsize::new(0),
    };
    let load = |_: &str| Ok(b"doc".to_vec());
    let resolver = FileResolver::new(Some(&load), Some(&uploader), Some(&|| 10));
    let input = history("");
    let (owner_tx, mut owner_cancel) = watch::channel(false);
    let (_waiter_tx, mut waiter_cancel) = watch::channel(false);

    let (owner, waiter) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(
            resolve_files(&input, Some(&resolver), &mut owner_cancel),
            async {
                uploader.pending.started.notified().await;
                let waiter = resolve_files(&input, Some(&resolver), &mut waiter_cancel);
                tokio::pin!(waiter);
                tokio::select! {
                    biased;
                    _ = &mut waiter => panic!("waiter finished before cancellation"),
                    () = tokio::task::yield_now() => {}
                }
                owner_tx.send(true).unwrap();
                waiter.await
            },
        )
    })
    .await
    .expect("the waiter should recover after the owner cancels");
    assert!(owner[0].files.is_empty());
    assert!(owner[0].content.contains("request cancelled"));
    assert_eq!(waiter[0].files[0].file_id, "fresh");
    assert_eq!(uploader.calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn owned_file_resolver_is_send_sync_static_and_reuses_cache_across_turns() {
    use std::sync::Arc;

    use arbitrate_deepseek::{OwnedFileResolver, resolve_files_owned};

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}
    assert_send_sync_static::<OwnedFileResolver>();

    let uploader = Arc::new(Uploader(AtomicUsize::new(0)));
    let time = Arc::new(AtomicI64::new(10));
    let clock_time = Arc::clone(&time);
    let resolver = Arc::new(OwnedFileResolver::new(
        Some(Arc::new(|_: &str| Ok(b"doc".to_vec()))),
        Some(uploader.clone()),
        Some(Arc::new(move || clock_time.load(Ordering::Relaxed))),
    ));

    let (_tx, mut cancel) = watch::channel(false);
    let mut other_cancel = cancel.clone();
    let input_default = history("");
    let input_alias = history(FILE_PURPOSE_TEXT_RECOGNITION);
    // 并发两路共享同一 Arc<OwnedFileResolver> 应合并为单次上传
    let (turn1_a, turn1_b) = tokio::join!(
        resolve_files_owned(&input_default, Some(resolver.as_ref()), &mut cancel),
        resolve_files_owned(&input_alias, Some(resolver.as_ref()), &mut other_cancel),
    );
    assert_eq!(turn1_a, turn1_b);
    assert_eq!(turn1_a[0].files[0].file_id, "file-1");
    assert_eq!(turn1_a[0].files[0].expires_at, 50);
    assert_eq!(uploader.0.load(Ordering::Relaxed), 1);

    // 跨 turn 复用内存缓存，不重复上传
    let turn2 = resolve_files_owned(&input_default, Some(resolver.as_ref()), &mut cancel).await;
    assert_eq!(turn2[0].files[0].file_id, "file-1");
    assert_eq!(uploader.0.load(Ordering::Relaxed), 1);

    // 过期后重新上传
    time.store(50, Ordering::Relaxed);
    let turn3 = resolve_files_owned(&input_default, Some(resolver.as_ref()), &mut cancel).await;
    assert_eq!(turn3[0].files[0].file_id, "file-2");
    assert_eq!(uploader.0.load(Ordering::Relaxed), 2);

    // 已取消上下文触发降级注记而非发起新上传
    let (cancel_tx, mut cancelled) = watch::channel(true);
    let _keep_tx = cancel_tx;
    let fresh_resolver = OwnedFileResolver::new(
        Some(Arc::new(|_: &str| Ok(b"doc".to_vec()))),
        Some(uploader.clone()),
        Some(Arc::new(|| 10)),
    );
    let cancelled_out =
        resolve_files_owned(&input_default, Some(&fresh_resolver), &mut cancelled).await;
    assert!(cancelled_out[0].files.is_empty());
    assert!(cancelled_out[0].content.contains("附件不可用"));
    assert_eq!(uploader.0.load(Ordering::Relaxed), 2);

    // 无上传器车道：活跃 file_id 透传，过期/缺失资产降级注记不 panic
    let read_only_resolver = OwnedFileResolver::new(None, None, Some(Arc::new(|| 10)));
    let mut mixed = history("");
    mixed[0].files.push(FilePart {
        asset: "live.pdf".into(),
        file_id: "live-id".into(),
        expires_at: 100,
        purpose: FILE_PURPOSE_TEXT_RECOGNITION.into(),
    });
    let degraded = resolve_files_owned(&mixed, Some(&read_only_resolver), &mut cancel).await;
    assert_eq!(degraded[0].files.len(), 1);
    assert_eq!(degraded[0].files[0].file_id, "live-id");
    assert!(
        degraded[0]
            .content
            .contains("[file: scan.pdf — 附件不可用: no Files API upload path on this lane]")
    );
}
