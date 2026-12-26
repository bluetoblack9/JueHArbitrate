use std::path::Path;
use std::sync::{Arc, Mutex};

use arbitrate_state::checkpoint::{ActionSummary, ChangeKind};
use arbitrate_tools::callbacks::{
    ApprovalCallback, ApprovalDecision, ApprovalFuture, ApprovalRequest, AskAnswer, AskQuestion,
    AskUserCallback, AskUserFuture, CostSink, QuestionOption, Snapshotter, ToolSpec,
};
use arbitrate_tools::{
    cancel::ExecContext,
    permission::{Policy, Preference},
    spawner::{AgentSpawner, Isolation, SpawnFuture, SpawnRequest, SpawnResult, SpawnStatus},
};
use serde_json::json;

struct StubCallbacks {
    costs: Mutex<Vec<f64>>,
    snapped: Mutex<Vec<String>>,
}

impl ApprovalCallback for StubCallbacks {
    fn approve<'a>(&'a self, _request: &'a ApprovalRequest) -> ApprovalFuture<'a> {
        Box::pin(async { Ok(ApprovalDecision::AllowOnce) })
    }
}

impl AskUserCallback for StubCallbacks {
    fn ask<'a>(&'a self, _questions: &'a [AskQuestion]) -> AskUserFuture<'a> {
        Box::pin(async {
            Ok(vec![AskAnswer {
                chosen_ids: vec!["opt-a".into()],
                free_text: String::new(),
                cancelled: false,
            }])
        })
    }
}

impl Snapshotter for StubCallbacks {
    fn snapshot_file(&self, path: &Path) -> Result<(), String> {
        self.snapped
            .lock()
            .unwrap()
            .push(format!("pre:{}", path.display()));
        Ok(())
    }

    fn finalise_snapshot(&self, path: &Path, after_bytes: &[u8]) -> Result<(), String> {
        self.snapped
            .lock()
            .unwrap()
            .push(format!("post:{}:{}", path.display(), after_bytes.len()));
        Ok(())
    }

    fn record_git_checkpoint(&self, summary: &ActionSummary) -> Result<(), String> {
        self.snapped
            .lock()
            .unwrap()
            .push(format!("git:{:?}:{}", summary.kind, summary.label));
        Ok(())
    }
}

impl CostSink for StubCallbacks {
    fn record_flat_cost(&self, usd: f64) {
        self.costs.lock().unwrap().push(usd);
    }
}

struct StubSpawner;

impl AgentSpawner for StubSpawner {
    fn spawn(&self, ctx: ExecContext, request: SpawnRequest) -> SpawnFuture<'_> {
        Box::pin(async move {
            assert_eq!(ctx.policy().pref(), Preference::Deny);
            let status = if request.background {
                SpawnStatus::BackgroundStarted
            } else {
                SpawnStatus::Completed
            };
            Ok(SpawnResult {
                subagent_id: "sub-1".into(),
                status,
                output: format!("echo:{}", request.prompt),
                diagnostics: Vec::new(),
            })
        })
    }
}

#[tokio::test]
async fn tools_decoupling_traits_and_provider_neutral_dto_work() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ToolSpec>();
    assert_send_sync::<Arc<dyn ApprovalCallback>>();
    assert_send_sync::<Arc<dyn AskUserCallback>>();
    assert_send_sync::<Arc<dyn Snapshotter>>();
    assert_send_sync::<Arc<dyn CostSink>>();
    assert_send_sync::<Arc<dyn AgentSpawner>>();

    let spec = ToolSpec {
        name: "read".into(),
        description: "Read file".into(),
        schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    };
    let encoded = serde_json::to_string(&spec).unwrap();
    assert!(encoded.contains(r#""name":"read""#));

    let stub = Arc::new(StubCallbacks {
        costs: Mutex::new(Vec::new()),
        snapped: Mutex::new(Vec::new()),
    });
    let approval: Arc<dyn ApprovalCallback> = stub.clone();
    let decision = approval
        .approve(&ApprovalRequest {
            kind: "write".into(),
            path: Some(Path::new("src/lib.rs").to_path_buf()),
            command: None,
            diff: Some("+line".into()),
            summary: "write file".into(),
        })
        .await
        .unwrap();
    assert_eq!(decision, ApprovalDecision::AllowOnce);

    let ask: Arc<dyn AskUserCallback> = stub.clone();
    let answers = ask
        .ask(&[AskQuestion {
            id: "q1".into(),
            header: Some("Confirm".into()),
            prompt: "Choose".into(),
            multi_select: false,
            options: vec![
                QuestionOption {
                    id: "opt-a".into(),
                    label: "A".into(),
                    description: None,
                    preview: None,
                },
                QuestionOption {
                    id: "opt-b".into(),
                    label: "B".into(),
                    description: None,
                    preview: None,
                },
            ],
        }])
        .await
        .unwrap();
    assert_eq!(answers[0].chosen_ids, vec!["opt-a"]);

    let snap: Arc<dyn Snapshotter> = stub.clone();
    snap.snapshot_file(Path::new("a.txt")).unwrap();
    snap.finalise_snapshot(Path::new("a.txt"), b"ok").unwrap();
    snap.record_git_checkpoint(&ActionSummary {
        kind: ChangeKind::Write,
        label: "write a.txt".into(),
    })
    .unwrap();
    assert_eq!(stub.snapped.lock().unwrap().len(), 3);

    let cost: Arc<dyn CostSink> = stub.clone();
    cost.record_flat_cost(0.01);
    assert_eq!(*stub.costs.lock().unwrap(), vec![0.01]);

    let spawner: Arc<dyn AgentSpawner> = Arc::new(StubSpawner);
    let ctx = ExecContext::new(Arc::new(Policy::new(".", Preference::Deny).unwrap()));
    let spawned = spawner
        .spawn(
            ctx,
            SpawnRequest {
                description: "Check contract".into(),
                agent_type: "research".into(),
                prompt: "inspect".into(),
                provider: String::new(),
                model: String::new(),
                isolation: Isolation::None,
                parent_turn: 0,
                background: false,
                session_id: String::new(),
            },
        )
        .await
        .unwrap();
    assert_eq!(spawned.status, SpawnStatus::Completed);
    assert_eq!(spawned.output, "echo:inspect");

    let bg_ctx = ExecContext::new(Arc::new(Policy::new(".", Preference::Deny).unwrap()));
    let bg_spawned = spawner
        .spawn(
            bg_ctx,
            SpawnRequest {
                description: "Check bg contract".into(),
                agent_type: "research".into(),
                prompt: "inspect-bg".into(),
                background: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(bg_spawned.status, SpawnStatus::BackgroundStarted);
    assert_eq!(bg_spawned.output, "echo:inspect-bg");
}
