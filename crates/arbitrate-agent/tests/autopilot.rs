#[path = "support/http.rs"]
mod http;

use arbitrate_agent::{
    Lane,
    autopilot::{Caps, Decomposer, DeepSeekDecomposer, Driver, Fleet, Outcome, Status, Task},
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Barrier, Notify, mpsc};

fn task(id: usize) -> Task {
    Task {
        id: format!("task-{id}"),
        title: format!("task {id}"),
        prompt: format!("work {id}"),
    }
}

struct Tasks(Result<Vec<Task>, String>);

impl Decomposer for Tasks {
    async fn decompose(&self, _: &str, _: usize, _: &CancelSignal) -> Result<Vec<Task>, String> {
        self.0.clone()
    }
}

fn response(content: &str) -> http::Reply {
    http::Reply::Json {
        status: 200,
        body: json!({"choices": [{"message": {"role": "assistant", "content": content}}]})
            .to_string(),
    }
}

#[tokio::test]
async fn decompose_roundtrip_filters_clamps_and_keeps_utf8() {
    let prefix = "a".repeat(59);
    let first_prompt = format!("{prefix}中\nmore");
    let wrapped = format!(
        "description\n```json\n{}\n```\nend",
        json!([
            null,
            {"title":"empty","prompt":null},
            {"prompt":"  "},
            {"title":null,"prompt":format!("\n {first_prompt}  ")},
            {"title":"  Named ","prompt":"  next  "},
            {"prompt":"omit past cap"}
        ])
    );
    let server = http::MockHttp::start(vec![response(&wrapped), response("[]")]);
    let Lane::DeepSeek(client) = http::deep(&server).lane else {
        panic!("DeepSeek fixture")
    };
    let decomposer = DeepSeekDecomposer::new(client, "planner-model".into());
    let (_, cancel) = CancelSource::new();
    let tasks = decomposer
        .decompose("split this", 2, &cancel)
        .await
        .unwrap();
    assert_eq!(
        tasks,
        [
            Task {
                id: "task-1".into(),
                title: prefix,
                prompt: first_prompt
            },
            Task {
                id: "task-2".into(),
                title: "Named".into(),
                prompt: "next".into()
            },
        ]
    );
    assert!(
        decomposer
            .decompose("nothing", 8, &cancel)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    let request = http::body(&server, 0);
    assert_eq!(request["model"], "planner-model");
    assert_ne!(request["stream"], true);
    assert!(request.get("tools").is_none());
    let messages = request["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "system");
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("AT MOST 2 INDEPENDENT")
    );
    assert_eq!(
        messages[1],
        json!({"role": "user", "content": "split this"})
    );
}

#[tokio::test]
async fn decompose_errors_are_distinct_from_empty_results() {
    let server = http::MockHttp::start(vec![
        response("no array"),
        response("[invalid]"),
        response(r#"[{"prompt":7}]"#),
        response(r#"[["title","prompt"]]"#),
        http::Reply::Json {
            status: 200,
            body: r#"{"choices":[]}"#.into(),
        },
    ]);
    let Lane::DeepSeek(client) = http::deep(&server).lane else {
        panic!("DeepSeek fixture")
    };
    let decomposer = DeepSeekDecomposer::new(client, "planner-model".into());
    let (_, cancel) = CancelSource::new();
    for reason in [
        "no JSON array",
        "not valid JSON",
        "not valid JSON",
        "not valid JSON",
        "no choices",
    ] {
        let error = decomposer
            .decompose("target", 8, &cancel)
            .await
            .unwrap_err();
        assert!(error.contains(reason), "{error}");
    }
}

struct CoordinatedFleet {
    start: mpsc::UnboundedSender<String>,
    end: mpsc::UnboundedSender<String>,
    first_pair: Barrier,
    release_first: Arc<Notify>,
}

impl Fleet for CoordinatedFleet {
    async fn run(&self, task: Task, _: &CancelSignal) -> Outcome {
        self.start.send(task.id.clone()).unwrap();
        if matches!(task.id.as_str(), "task-1" | "task-2") {
            self.first_pair.wait().await;
        }
        let result = match task.id.as_str() {
            "task-1" => {
                self.release_first.notified().await;
                Outcome {
                    task: task.clone(),
                    status: Status::Done,
                    tokens: 17,
                    cost_usd: 0.0025,
                    ..Outcome::default()
                }
            }
            "task-2" => Outcome::failed(task.clone(), "one task failed"),
            "task-3" => panic!("one task panicked"),
            _ => Outcome {
                task: task.clone(),
                status: Status::Done,
                tokens: 5,
                cost_usd: 0.001,
                ..Outcome::default()
            },
        };
        self.end.send(task.id).unwrap();
        result
    }
}

#[tokio::test]
async fn parallel_order_and_limits() {
    let (start, mut started) = mpsc::unbounded_channel();
    let (end, mut ended) = mpsc::unbounded_channel();
    let release_first = Arc::new(Notify::new());
    let driver = Driver::new(
        Tasks(Ok((1..=6).map(task).collect())),
        CoordinatedFleet {
            start,
            end,
            first_pair: Barrier::new(2),
            release_first: release_first.clone(),
        },
        Caps {
            max_tasks: 4,
            max_concurrent: 2,
            ..Caps::default()
        },
    );
    let (_, cancel) = CancelSource::new();
    let (report, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(driver.run("split work", &cancel), async {
            let mut first = [started.recv().await.unwrap(), started.recv().await.unwrap()];
            first.sort();
            assert_eq!(first, ["task-1", "task-2"]);
            assert_eq!(ended.recv().await.unwrap(), "task-2");
            assert_eq!(started.recv().await.unwrap(), "task-3");
            assert_eq!(started.recv().await.unwrap(), "task-4");
            assert_eq!(ended.recv().await.unwrap(), "task-4");
            release_first.notify_one();
        })
    })
    .await
    .unwrap();
    let report = report.unwrap();
    assert_eq!(
        report
            .outcomes
            .iter()
            .map(|outcome| outcome.task.id.as_str())
            .collect::<Vec<_>>(),
        ["task-1", "task-2", "task-3", "task-4"]
    );
    assert_eq!(
        (report.done, report.failed, report.total_tokens),
        (2, 2, 22)
    );
    assert!((report.total_cost_usd - 0.0035).abs() < 1e-12);
    assert_eq!(report.outcomes[1].summary, "one task failed");
    assert!(report.outcomes[2].summary.contains("panic:"));
}

struct WaitingFleet {
    active: Arc<Barrier>,
    drained: Arc<Mutex<Vec<String>>>,
}

impl Fleet for WaitingFleet {
    async fn run(&self, task: Task, cancel: &CancelSignal) -> Outcome {
        self.active.wait().await;
        cancel.cancelled().await;
        tokio::task::yield_now().await;
        self.drained.lock().unwrap().push(task.id.clone());
        Outcome::failed(task, "active task canceled")
    }
}

#[tokio::test]
async fn cancellation_joins_active_tasks_and_leaves_waiting_tasks_unstarted() {
    let gate = Arc::new(Barrier::new(3));
    let drained = Arc::new(Mutex::new(Vec::new()));
    let (source, cancel) = CancelSource::new();
    let driver = Driver::new(
        Tasks(Ok((1..=5).map(task).collect())),
        WaitingFleet {
            active: gate.clone(),
            drained: drained.clone(),
        },
        Caps {
            max_concurrent: 2,
            ..Caps::default()
        },
    );
    let (report, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(driver.run("split work", &cancel), async {
            gate.wait().await;
            source.cancel();
        })
    })
    .await
    .unwrap();
    let report = report.unwrap();
    let mut drained = drained.lock().unwrap();
    drained.sort();
    assert_eq!(*drained, ["task-1", "task-2"]);
    assert_eq!((report.done, report.failed), (0, 5));
    assert!(
        report.outcomes[2..]
            .iter()
            .all(|outcome| outcome.summary.contains("canceled"))
    );
}

#[tokio::test(start_paused = true)]
async fn timeout_cancels_active_work_and_preserves_unstarted_slots() {
    let (_, cancel) = CancelSource::new();
    let drained = Arc::new(Mutex::new(Vec::new()));
    let driver = Driver::new(
        Tasks(Ok((1..=3).map(task).collect())),
        WaitingFleet {
            active: Arc::new(Barrier::new(2)),
            drained: drained.clone(),
        },
        Caps {
            max_concurrent: 2,
            timeout: Duration::from_secs(1),
            ..Caps::default()
        },
    );
    let report = tokio::time::timeout(Duration::from_secs(5), driver.run("target", &cancel))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(drained.lock().unwrap().len(), 2);
    assert_eq!(report.failed, 3);
    assert_eq!(report.outcomes[2].task.id, "task-3");
    assert_eq!(report.outcomes[2].summary, "autopilot timed out");
}

struct NoFleet;

impl Fleet for NoFleet {
    async fn run(&self, _: Task, _: &CancelSignal) -> Outcome {
        panic!("fleet must not launch");
    }
}

struct SlowDecomposition;

impl Decomposer for SlowDecomposition {
    async fn decompose(
        &self,
        _: &str,
        _: usize,
        cancel: &CancelSignal,
    ) -> Result<Vec<Task>, String> {
        cancel.cancelled().await;
        Err("cancelled".into())
    }
}

#[tokio::test(start_paused = true)]
async fn decomposition_failure_timeout_and_empty_result() {
    let (_, cancel) = CancelSource::new();
    let driver = Driver::new(
        Tasks(Err("bad model response".into())),
        NoFleet,
        Caps::default(),
    );
    let error = driver.run("target", &cancel).await.unwrap_err();
    assert!(error.contains("decompose") && error.contains("bad model response"));

    let caps = Caps {
        timeout: Duration::from_secs(1),
        ..Caps::default()
    };
    let error = Driver::new(SlowDecomposition, NoFleet, caps)
        .run("target", &cancel)
        .await
        .unwrap_err();
    assert!(
        error.contains("decompose") && error.contains("timed out"),
        "{error}"
    );

    let report = Driver::new(Tasks(Ok(Vec::new())), NoFleet, Caps::default())
        .run("target", &cancel)
        .await
        .unwrap();
    assert_eq!(report.event(), "autopilot.completed");
    assert_eq!(report.title(), "autopilot: 0/0 done");
    assert_eq!(report.body(), "autopilot \"target\" — 0/0 done, $0");
}

struct EvidenceFleet;

impl Fleet for EvidenceFleet {
    async fn run(&self, task: Task, _: &CancelSignal) -> Outcome {
        if task.id == "task-1" {
            Outcome {
                task,
                status: Status::Done,
                summary: "details for result consumer".into(),
                worktree: Some("tree-path".into()),
                commit: "aabbccdd".into(),
                tokens: 300,
                cost_usd: 0.0025,
                files: 2,
                insertions: 14,
                deletions: 3,
            }
        } else {
            Outcome::failed(task, "details for failure consumer")
        }
    }
}

#[tokio::test]
async fn report_evidence() {
    let (_, cancel) = CancelSource::new();
    let goal = format!("{}中的其余文本", "a".repeat(59));
    let report = Driver::new(
        Tasks(Ok(vec![task(1), task(2)])),
        EvidenceFleet,
        Caps::default(),
    )
    .run(&goal, &cancel)
    .await
    .unwrap();
    assert_eq!(report.goal, goal);
    assert_eq!(report.event(), "autopilot.completed");
    assert_eq!(report.title(), "autopilot: 1/2 done");
    assert_eq!((report.total_tokens, report.total_cost_usd), (300, 0.0025));
    assert_eq!(
        report.body(),
        format!(
            "autopilot \"{}…\" — 1/2 done, 1 failed, $0.0025\n  ✓ task 1  [aabbccdd]  → tree-path  Δ2f +14/-3 · 300tok · $0.0025\n  ✗ task 2  Δ0f +0/-0 · 0tok · $0",
            "a".repeat(59),
        )
    );
    let report = Driver::new(Tasks(Ok(vec![task(2)])), EvidenceFleet, Caps::default())
        .run("goal", &cancel)
        .await
        .unwrap();
    assert_eq!(report.event(), "autopilot.failed");
    assert_eq!(report.title(), "autopilot: 0/1 done");
}
