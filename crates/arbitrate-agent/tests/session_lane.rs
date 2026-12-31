#[allow(dead_code)]
mod context_support;

use arbitrate_agent::{
    AgentConfig, Lane,
    session::{SessionBuilder, Storage},
};
use arbitrate_core::{
    paths::{Paths, canonical_project_root},
    types::FilePart,
};
use arbitrate_llm::{ChatRequest, Event as LlmEvent, Provider, ProviderFuture, TurnDone};
use arbitrate_state::session::{Session, Store};
use arbitrate_tools::{cancel::CancelSource, permission::Preference};
use context_support::{MockHttp, client, json, response};
use serde_json::json as value;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::{mpsc, watch};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-session-lane-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct StubProvider {
    name: &'static str,
    block_on_chat: bool,
}

impl Provider for StubProvider {
    fn chat_stream<'a>(
        &'a self,
        _req: &'a ChatRequest,
        _cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        let block = self.block_on_chat;
        Box::pin(async move {
            let (tx, rx) = mpsc::channel(4);
            if block {
                tokio::spawn(async move {
                    tx.closed().await;
                });
            } else {
                let _ = tx
                    .send(LlmEvent::TurnDone(TurnDone {
                        finish_reason: "stop".to_owned(),
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                    }))
                    .await;
            }
            Ok(rx)
        })
    }

    fn name(&self) -> &str {
        self.name
    }
}

#[tokio::test]
async fn set_lane_with_assets_switches_router_uploader_preserves_cost_and_no_save() {
    let root = TempDir::new("switch");
    let home = root.path().join("home");
    let project = root.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let project = canonical_project_root(&project).unwrap();
    let pdf = project.join("spec.pdf");
    std::fs::write(&pdf, b"%PDF-1.4 fixture").unwrap();

    let paths = Paths::from_root(&home);
    let (_cancel_src, cancel) = CancelSource::new();

    // 1. Persistent session starts on non-DeepSeek provider lane.
    let store = Store::at(paths.sessions()).unwrap();
    let session = Session::new("glm-5.3", &project.to_string_lossy(), "", false, false).unwrap();
    let glm_lane = Lane::Provider(Arc::new(StubProvider {
        name: "GLM",
        block_on_chat: false,
    }));
    let cfg = AgentConfig::new(glm_lane.clone(), "glm-5.3");
    let builder =
        SessionBuilder::new(&paths, &project, cfg, Preference::Deny, "2026-12-30").unwrap();
    let mut rt = builder
        .start(Storage::Create { store, session }, &cancel)
        .await
        .unwrap();

    // On GLM lane, document routing degrades to DeepSeek-lane note.
    let (routed, files) = rt.router.route(&cancel, "check @spec.pdf").await;
    assert!(files.is_empty());
    assert!(routed.contains("文件输入需 DeepSeek 车道"), "{routed}");

    // Switch to DeepSeek lane pointing at loopback fixture (3 replies:
    // 1st for Router::route upload, 2nd for send-time file_resolver re-upload of expired FilePart,
    // 3rd for the DeepSeek chat completion response).
    let server = MockHttp::start(vec![
        json(
            200,
            value!({
                "id": "file-fixture-1",
                "object": "file",
                "bytes": 16,
                "filename": "spec.pdf",
                "purpose": "text_recognition",
                "created_at": 1000,
                "expires_at": 1999999999,
                "page_count": 10
            }),
        ),
        json(
            200,
            value!({
                "id": "file-reupload-2",
                "object": "file",
                "bytes": 16,
                "filename": "spec.pdf",
                "purpose": "text_recognition",
                "created_at": 1000,
                "expires_at": 1999999999,
                "page_count": 10
            }),
        ),
        response("reupload verified", "stop"),
    ]);
    let ds_client = Arc::new(client(&server));
    rt.set_lane_with_assets(Lane::DeepSeek(ds_client.clone()), "deepseek-flash", &paths)
        .unwrap();
    assert_eq!(rt.agent.model(), "deepseek-flash");

    // Document routing now uploads via new DeepSeek uploader and records parse cost into Tracker.
    let (routed, files) = rt.router.route(&cancel, "check @spec.pdf").await;
    assert_eq!(files.len(), 1, "{routed}");
    assert_eq!(files[0].file_id, "file-fixture-1");
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    assert!(
        rt.tracker.cumulative_cost() > 0.0,
        "TrackerCostSink must remain attached after lane switch"
    );

    // Send-time file_resolver was also refreshed: passing an expired FilePart into
    // `agent.prompt_files` re-uploads the stored asset via the new DeepSeek uploader
    // and sends the refreshed file_id ("file-reupload-2") in the chat request.
    let expired_part = FilePart {
        asset: files[0].asset.clone(),
        file_id: "stale-id".into(),
        expires_at: 1,
        purpose: files[0].purpose.clone(),
    };
    let mut rx = rt
        .agent
        .prompt_files("recheck", vec![], vec![expired_part], cancel.clone())
        .unwrap();
    while rx.recv().await.is_some() {}
    rt.agent.wait_idle().await;
    {
        let reqs = server.requests.lock().unwrap();
        assert_eq!(reqs.len(), 3, "expected route upload + reupload + chat");
        assert_eq!(reqs[1].path, "/files");
        assert!(
            reqs[2].body.contains("file-reupload-2"),
            "chat request should reference refreshed file_id; body={}",
            reqs[2].body
        );
    }

    // Switch back to GLM lane: uploader drops back to None.
    rt.set_lane_with_assets(glm_lane, "glm-5.3", &paths)
        .unwrap();
    assert_eq!(rt.agent.model(), "glm-5.3");
    let (routed, files) = rt.router.route(&cancel, "check @spec.pdf").await;
    assert!(files.is_empty());
    assert!(routed.contains("文件输入需 DeepSeek 车道"), "{routed}");

    rt.shutdown().await;

    // 2. Under --no-save (Storage::Memory(None)), switching to DeepSeek never writes project assets.
    let nosave_home = root.path().join("home-nosave");
    let nosave_paths = Paths::from_root(&nosave_home);
    let builder = SessionBuilder::new(
        &nosave_paths,
        &project,
        AgentConfig::new(
            Lane::Provider(Arc::new(StubProvider {
                name: "GLM",
                block_on_chat: false,
            })),
            "glm-5.3",
        ),
        Preference::Deny,
        "2026-12-30",
    )
    .unwrap();
    let mut rt_nosave = builder.start(Storage::Memory(None), &cancel).await.unwrap();
    rt_nosave
        .set_lane_with_assets(Lane::DeepSeek(ds_client), "deepseek-flash", &nosave_paths)
        .unwrap();
    let (routed, files) = rt_nosave.router.route(&cancel, "check @spec.pdf").await;
    assert!(files.is_empty());
    assert!(routed.contains("资产库不可用"), "{routed}");
    assert!(!nosave_paths.project_assets(&project).exists());
    rt_nosave.shutdown().await;
}

#[tokio::test]
async fn set_lane_with_assets_rejects_while_prompt_is_active() {
    let root = TempDir::new("busy");
    let home = root.path().join("home");
    let project = root.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let project = canonical_project_root(&project).unwrap();
    let paths = Paths::from_root(&home);
    let (cancel_src, cancel) = CancelSource::new();

    let blocking = Lane::Provider(Arc::new(StubProvider {
        name: "GLM",
        block_on_chat: true,
    }));
    let builder = SessionBuilder::new(
        &paths,
        &project,
        AgentConfig::new(blocking.clone(), "glm-5.3"),
        Preference::Deny,
        "2026-12-30",
    )
    .unwrap();
    let mut rt = builder.start(Storage::Memory(None), &cancel).await.unwrap();

    let mut rx = rt.agent.prompt("hello", cancel.clone()).unwrap();
    let err = rt
        .set_lane_with_assets(blocking, "glm-5.3", &paths)
        .expect_err("must reject lane swap while prompt is active");
    assert!(err.contains("prompt in progress"), "{err}");

    cancel_src.cancel();
    while rx.recv().await.is_some() {}
    rt.agent.wait_idle().await;
    rt.shutdown().await;
}
