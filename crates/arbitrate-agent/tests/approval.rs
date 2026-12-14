mod support;
#[path = "support/tools.rs"]
mod tools;

use std::collections::VecDeque;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arbitrate_agent::{Agent, Event, TOOL_ERROR_PREFIX};
use arbitrate_core::paths::Paths;
use arbitrate_state::memory::ProjectMemory;
use arbitrate_tools::askuser::Mode;
use arbitrate_tools::callbacks::{
    ApprovalCallback, ApprovalDecision, ApprovalFuture, ApprovalRequest, AskAnswer, AskQuestion,
    AskUserCallback, AskUserFuture,
};
use arbitrate_tools::cancel::CancelSource;
use arbitrate_tools::permission::{Kind, Preference, Workflow};
use serde_json::{Value, json};
use support::{Script, answer, call, done, run};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use tools::{Fixture, PROPOSAL};

struct Approvals(Mutex<(VecDeque<ApprovalDecision>, Vec<ApprovalRequest>)>);

impl ApprovalCallback for Approvals {
    fn approve<'a>(&'a self, request: &'a ApprovalRequest) -> ApprovalFuture<'a> {
        Box::pin(async move {
            let mut calls = self.0.lock().unwrap();
            calls.1.push(request.clone());
            Ok(calls.0.pop_front().expect("unexpected approval"))
        })
    }
}

fn write_call(id: &str, path: &str) -> arbitrate_llm::Event {
    let args = json!({"path": path, "content": format!("content for {path}")});
    call(id, "write", &args.to_string())
}

fn remember_call(id: &str) -> arbitrate_llm::Event {
    let args = json!({"name": id, "tagline": "persist the decision", "content": format!("rationale for {id}")});
    call(id, "memory_remember", &args.to_string())
}

fn result(agent: &Agent, id: &str) -> String {
    agent
        .messages()
        .into_iter()
        .find(|message| message.role == "tool" && message.tool_call_id == id)
        .expect("missing paired tool result")
        .content
}

#[tokio::test]
async fn callbacks_follow_workflow_and_file_change_scope() {
    let mut fixture = Fixture::new(&["approve"]);
    let policy = fixture.bridge.policy.clone();
    let project = fixture.dir.0.join("project");
    fs::create_dir(&project).unwrap();
    policy.reanchor(&project).unwrap();
    let paths = Paths::from_root(fixture.dir.0.join("memory-data"));
    let memory = Arc::new(ProjectMemory::load_or_create(&paths, &project, 10).unwrap());
    fixture.deps.memory.project = Some(memory.clone());
    let approvals = Arc::new(Approvals(Mutex::new((
        [
            ApprovalDecision::Deny {
                reason: Some("fixture rejected the write".into()),
            },
            ApprovalDecision::AllowOnce,
            ApprovalDecision::AllowKindForSession,
            ApprovalDecision::AllowOnce,
        ]
        .into(),
        Vec::new(),
    ))));
    policy.set_approval_callback(Some(approvals.clone()));
    let (dir, tools) = fixture.build().await;
    let provider = Script::new(vec![
        vec![
            write_call("inside", "inside.txt"),
            write_call("outside", "../outside.txt"),
            remember_call("denied"),
            remember_call("once"),
            remember_call("remember"),
            remember_call("cached"),
            done("tool_calls"),
        ],
        answer("first batch assessed"),
        vec![
            write_call("analysis", "analysis.txt"),
            remember_call("analysis-memory"),
            call("proposal", "propose", PROPOSAL),
            write_call("execute", "execute.txt"),
            remember_call("execute-memory"),
            done("tool_calls"),
        ],
        answer("second batch assessed"),
    ]);
    let mut config = provider.config();
    config.system_prompt = "fixture system".into();
    config.tools = Some(tools);
    let agent = Agent::new(config, Vec::new());
    let initial = run(&agent, "review the writes").await;
    assert!(
        initial.iter().any(|event| matches!(
            event, Event::ToolExecEnd { call_id, result, err: None, .. }
                if call_id == "denied" && result.contains("fixture rejected the write")
        )),
        "{initial:?}"
    );
    assert!(result(&agent, "denied").starts_with(TOOL_ERROR_PREFIX));
    assert!(result(&agent, "outside").contains("outside the working directory"));
    assert!(!dir.0.join("outside.txt").exists());
    assert_eq!(
        fs::read_to_string(project.join("inside.txt")).unwrap(),
        "content for inside.txt"
    );
    assert!(memory.get("denied").is_none());
    for name in ["once", "remember", "cached"] {
        assert_eq!(
            memory.get(name).unwrap().content,
            format!("rationale for {name}")
        );
    }
    assert_eq!(approvals.0.lock().unwrap().1.len(), 3);
    assert!(policy.always_allowed(Kind::MemoryRemember));

    policy.set_workflow(Workflow::PlanAnalyze);
    let after_change = run(&agent, "approve a plan before applying the write").await;
    assert!(after_change.iter().any(|event| matches!(
        event, Event::ToolExecEnd { call_id, result, err: None, .. }
            if call_id == "analysis" && result.contains("plan mode")
    )));
    assert!(!project.join("analysis.txt").exists());
    assert!(result(&agent, "analysis-memory").contains("plan mode"));
    assert!(memory.get("analysis-memory").is_none());
    assert!(after_change.iter().any(|event| matches!(
        event, Event::PlanProposalApproved { steps } if steps == &["one", "two"]
    )));
    assert_eq!(
        fs::read_to_string(project.join("execute.txt")).unwrap(),
        "content for execute.txt"
    );
    assert_eq!(
        memory.get("execute-memory").unwrap().content,
        "rationale for execute-memory"
    );
    let approvals = approvals.0.lock().unwrap();
    assert!(approvals.0.is_empty());
    assert_eq!(approvals.1.len(), 4);
    for (request, name) in approvals
        .1
        .iter()
        .zip(["denied", "once", "remember", "execute-memory"])
    {
        assert_eq!(request.kind, Kind::MemoryRemember.as_str());
        assert_eq!(
            request.summary,
            format!("save memory: {name} — persist the decision")
        );
    }
    assert_eq!(policy.workflow(), Workflow::PlanExecute);
    assert_eq!(policy.pref(), Preference::Ask);
    assert!(!policy.always_allowed(Kind::MemoryRemember));
    assert_eq!(agent.messages()[0].content, "fixture system");
}

type PickerState = (VecDeque<Vec<AskAnswer>>, Vec<Vec<AskQuestion>>);
struct PickerResponses(Mutex<PickerState>);

impl AskUserCallback for PickerResponses {
    fn ask<'a>(&'a self, questions: &'a [AskQuestion]) -> AskUserFuture<'a> {
        Box::pin(async move {
            let mut calls = self.0.lock().unwrap();
            calls.1.push(questions.to_vec());
            Ok(calls.0.pop_front().expect("unexpected picker"))
        })
    }
}

fn selected(id: &str) -> AskAnswer {
    AskAnswer {
        chosen_ids: vec![id.into()],
        free_text: String::new(),
        cancelled: false,
    }
}

#[tokio::test]
async fn ask_user_uses_callback_only_in_interactive_mode() {
    const ASK: &str = r#"{"question":"Which format?","header":"Storage","options":[{"id":"jsonl","label":"JSON Lines"},{"id":"sqlite","label":"SQLite"}]}"#;
    let fixture = Fixture::new(&[]);
    let ask = fixture.deps.ask_user.clone();
    let callback = Arc::new(PickerResponses(Mutex::new((
        [vec![selected("jsonl")]].into(),
        Vec::new(),
    ))));
    ask.set_batch_callback(Some(callback.clone()));
    ask.set_mode(Mode::Disabled);
    let (_dir, tools) = fixture.build().await;
    let provider = Script::new(vec![
        vec![call("disabled", "ask_user", ASK), done("tool_calls")],
        answer("plain text"),
        vec![call("interactive", "ask_user", ASK), done("tool_calls")],
        answer("confirmed"),
    ]);
    let mut config = provider.config();
    config.tools = Some(tools);
    let agent = Agent::new(config, Vec::new());
    run(&agent, "headless").await;
    assert!(result(&agent, "disabled").contains("plain-text question"));
    assert!(callback.0.lock().unwrap().1.is_empty());
    ask.set_mode(Mode::Ask);
    run(&agent, "interactive").await;
    assert_eq!(
        serde_json::from_str::<Value>(&result(&agent, "interactive")).unwrap(),
        json!({"chosen_ids":["jsonl"]})
    );
    let calls = callback.0.lock().unwrap();
    assert_eq!(calls.1.len(), 1);
    assert_eq!(calls.1[0][0].prompt, "Which format?");
    assert_eq!(calls.1[0][0].header.as_deref(), Some("Storage"));
}

#[tokio::test]
async fn picker_escape_clears_plan_but_missing_and_malformed_answers_keep_progress() {
    let fixture = Fixture::new(&[]);
    let bridge = fixture.bridge.clone();
    let callback = Arc::new(PickerResponses(Mutex::new((
        [
            Vec::new(),
            vec![selected("not-offered")],
            vec![AskAnswer {
                cancelled: true,
                chosen_ids: Vec::new(),
                free_text: String::new(),
            }],
        ]
        .into(),
        Vec::new(),
    ))));
    fixture
        .deps
        .ask_user
        .set_batch_callback(Some(callback.clone()));
    bridge.policy.set_workflow(Workflow::PlanAnalyze);
    bridge.plan.seed(&["keep previous progress".into()]);
    let previous = bridge.plan.snapshot();
    let (_dir, tools) = fixture.build().await;
    let provider = Script::new(
        ["missing", "invalid", "escape"]
            .into_iter()
            .flat_map(|id| {
                [
                    vec![call(id, "propose", PROPOSAL), done("tool_calls")],
                    answer("finished"),
                ]
            })
            .collect(),
    );
    let mut config = provider.config();
    config.tools = Some(tools);
    let agent = Agent::new(config, Vec::new());
    for id in ["missing", "invalid"] {
        let events = run(&agent, id).await;
        assert_eq!(bridge.policy.workflow(), Workflow::PlanAnalyze);
        assert_eq!(bridge.plan.snapshot(), previous);
        assert!(result(&agent, id).starts_with(TOOL_ERROR_PREFIX));
        assert!(!events.iter().any(|event| matches!(
            event,
            Event::PlanProposalApproved { .. } | Event::PlanProposalCancelled
        )));
    }
    let events = run(&agent, "escape").await;
    assert!(result(&agent, "escape").starts_with("[plan: cancelled]"));
    assert_eq!(bridge.policy.workflow(), Workflow::None);
    assert!(bridge.plan.snapshot().0.is_empty());
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::PlanProposalCancelled))
    );
    assert_eq!(callback.0.lock().unwrap().1.len(), 3);
}

struct WaitingPicker(mpsc::UnboundedSender<oneshot::Sender<Vec<AskAnswer>>>);

impl AskUserCallback for WaitingPicker {
    fn ask<'a>(&'a self, _: &'a [AskQuestion]) -> AskUserFuture<'a> {
        Box::pin(async move {
            let (send, answer) = oneshot::channel();
            self.0.send(send).unwrap();
            answer.await.map_err(|error| error.to_string())
        })
    }
}

#[tokio::test]
async fn cancel_while_picker_waits_discards_late_approval() {
    let fixture = Fixture::new(&[]);
    let job = fixture.deps.jobs.launch("session fixture").unwrap();
    job.set_killer(Arc::new(|| Ok(())));
    let bridge = fixture.bridge.clone();
    bridge.policy.set_workflow(Workflow::PlanAnalyze);
    bridge.plan.seed(&["existing step".into()]);
    let before = bridge.plan.snapshot();
    let (waiting, mut reply) = mpsc::unbounded_channel();
    fixture
        .deps
        .ask_user
        .set_batch_callback(Some(Arc::new(WaitingPicker(waiting))));
    let (_dir, tools) = fixture.build().await;
    let provider = Script::new(vec![vec![
        call("waiting", "propose", PROPOSAL),
        done("tool_calls"),
    ]]);
    let mut config = provider.config();
    let resources = tools.tools.clone();
    config.tools = Some(tools);
    let agent = Agent::new(config, Vec::new());
    let (_source, cancel) = CancelSource::new();
    let mut events = agent.prompt("wait for approval", cancel).unwrap();
    let mut late_answer = timeout(Duration::from_secs(4), reply.recv())
        .await
        .unwrap()
        .unwrap();
    agent.cancel();
    timeout(Duration::from_secs(4), late_answer.closed())
        .await
        .unwrap();
    assert!(late_answer.send(vec![selected("approve_batch")]).is_err());
    let events = timeout(Duration::from_secs(4), async {
        let mut collected = Vec::new();
        while let Some(event) = events.recv().await {
            collected.push(event);
        }
        collected
    })
    .await
    .unwrap();
    assert!(events.iter().any(|event| matches!(
        event, Event::ToolExecEnd { call_id, err: Some(error), .. }
            if call_id == "waiting" && error.contains("cancel")
    )));
    assert!(!events.iter().any(|event| matches!(
        event,
        Event::PlanProposalApproved { .. } | Event::PlanProposalCancelled
    )));
    assert_eq!(bridge.policy.workflow(), Workflow::PlanAnalyze);
    assert_eq!(bridge.plan.snapshot(), before);
    assert!(!bridge.policy.pre_approved());
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(job.status(), arbitrate_tools::bgjob::Status::Running);
    assert!(resources.shutdown().await.is_empty());
    assert_eq!(job.status(), arbitrate_tools::bgjob::Status::Killed);
}

struct CancelBeforeReply(CancelSource);
impl AskUserCallback for CancelBeforeReply {
    fn ask<'a>(&'a self, _: &'a [AskQuestion]) -> AskUserFuture<'a> {
        Box::pin(async move {
            self.0.cancel();
            Ok(vec![selected("approve_batch")])
        })
    }
}
#[tokio::test]
async fn cancellation_in_the_same_poll_as_the_picker_reply_wins() {
    let fixture = Fixture::new(&[]);
    let bridge = fixture.bridge.clone();
    bridge.policy.set_workflow(Workflow::PlanAnalyze);
    let (source, cancel) = CancelSource::new();
    fixture
        .deps
        .ask_user
        .set_batch_callback(Some(Arc::new(CancelBeforeReply(source))));
    let (_dir, tools) = fixture.build().await;
    let provider = Script::new(vec![vec![
        call("p", "propose", PROPOSAL),
        done("tool_calls"),
    ]]);
    let mut cfg = provider.config();
    cfg.tools = Some(tools);
    let a = Agent::new(cfg, vec![]);
    let mut rx = a.prompt("approval", cancel).unwrap();
    let mut events = vec![];
    while let Some(e) = rx.recv().await {
        events.push(e);
    }
    assert_eq!(bridge.policy.workflow(), Workflow::PlanAnalyze);
    assert!(bridge.plan.snapshot().0.is_empty());
    assert!(!events.iter().any(|e| matches!(
        e,
        Event::PlanProposalApproved { .. } | Event::PlanProposalCancelled
    )));
    assert!(result(&a, "p").starts_with("tool error: "));
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}
