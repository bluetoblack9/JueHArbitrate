#[path = "../../../tests/support/event_contract.rs"]
mod event_contract;
#[path = "support/http.rs"]
mod http;
mod support;
#[path = "support/tools.rs"]
mod tools;

use std::collections::BTreeSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use arbitrate_agent::{
    Agent, Event,
    hooks::{HookFuture, Observer, PreTurnEvent},
};
use arbitrate_core::types::Usage;
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource},
    permission::Workflow,
    tools::{DeepSeekTools, plan::Status, think},
};
use event_contract::{KINDS, SCENARIOS, required_fields};
use http::{MockHttp, Reply, body, deep, response, sse};
use serde_json::{Value, json};
use support::{Script, answer, call, done, run};
use tokio::{sync::mpsc, task::JoinSet, time::timeout};
use tools::{Fixture, PROPOSAL, START};

const DEADLINE: Duration = Duration::from_secs(10);

fn fields(event: &Event) -> (&'static str, Value) {
    match event {
        Event::AgentStart => ("AgentStart", json!({})),
        Event::AgentEnd {
            turns,
            tool_calls,
            usage,
        } => (
            "AgentEnd",
            json!({"turns":turns, "tool_calls":tool_calls, "usage":usage}),
        ),
        Event::TurnStart { index } => ("TurnStart", json!({"index":index})),
        Event::TurnEnd {
            index,
            tool_calls,
            usage,
        } => (
            "TurnEnd",
            json!({"index":index, "tool_calls":tool_calls, "usage":usage}),
        ),
        Event::MessageStart { message } => (
            "MessageStart",
            json!({"role":message.role, "tool_call_id":message.tool_call_id}),
        ),
        Event::MessageDelta { delta, reasoning } => (
            "MessageDelta",
            json!({"delta":delta, "reasoning":reasoning}),
        ),
        Event::MessageEnd { message } => (
            "MessageEnd",
            json!({"role":message.role, "tool_call_id":message.tool_call_id, "has_tool_calls":!message.tool_calls.is_empty()}),
        ),
        Event::ToolExecStart {
            call_id,
            name,
            args,
        } => (
            "ToolExecStart",
            json!({"call_id":call_id, "name":name, "args":args}),
        ),
        Event::ToolDelta {
            call_id,
            name,
            delta,
            reasoning,
        } => (
            "ToolDelta",
            json!({"call_id":call_id, "name":name, "delta":delta, "reasoning":reasoning}),
        ),
        Event::ToolExecEnd {
            call_id,
            name,
            args,
            result,
            err,
        } => (
            "ToolExecEnd",
            json!({"call_id":call_id, "name":name, "args":args, "result":result, "err":err}),
        ),
        Event::ErrorEvent { err } => ("ErrorEvent", json!({"err":err})),
        Event::PlanProposalApproved { steps } => ("PlanProposalApproved", json!({"steps":steps})),
        Event::PlanProposalAdjustRequested { feedback } => {
            ("PlanProposalAdjustRequested", json!({"feedback":feedback}))
        }
        Event::PlanProposalCancelled => ("PlanProposalCancelled", json!({})),
        Event::PlanStepUpdated { steps, current_idx } => {
            let steps: Vec<_> = steps
                .iter()
                .map(|step| json!({"text":step.text, "status":step.status}))
                .collect();
            (
                "PlanStepUpdated",
                json!({"steps":steps, "current_idx":current_idx}),
            )
        }
    }
}

#[tokio::test]
async fn all_fifteen_kinds_are_accounted_for() {
    let expected = BTreeSet::from(KINDS);
    let mut fixtures = BTreeSet::new();
    for (scenario, jsonl) in SCENARIOS {
        for line in jsonl.lines() {
            let entry: Value = serde_json::from_str(line).unwrap();
            let kind = entry["kind"].as_str().unwrap();
            assert!(expected.contains(kind), "{scenario}: unexpected {kind}");
            for field in required_fields(kind) {
                assert!(
                    entry["fields"].get(field).is_some(),
                    "{scenario}: {kind}.{field}"
                );
            }
            fixtures.insert(kind.to_owned());
        }
    }
    assert_eq!(fixtures.len(), 11);

    let scenarios = [
        ("plain text", plain_text().await),
        ("tool call", tool_call(false).await),
        ("permission down", tool_call(true).await),
        ("plan", plan_decisions().await),
        ("unconfirmed call", unconfirmed_call().await),
        ("streaming think", streaming_think().await),
    ];
    let mut runtime = BTreeSet::new();
    for (scenario, events) in scenarios {
        for event in events {
            let (kind, fields) = fields(&event);
            for field in required_fields(kind) {
                assert!(fields.get(field).is_some(), "{scenario}: {kind}.{field}");
            }
            runtime.insert(kind);
        }
    }
    assert_eq!(runtime, expected);
    assert_eq!(
        fixtures
            .iter()
            .map(String::as_str)
            .chain(runtime)
            .collect::<BTreeSet<_>>(),
        expected
    );
}

async fn plain_text() -> Vec<Event> {
    let server = MockHttp::start(vec![sse(concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Plan\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\" world\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n",
        "data: [DONE]\n\n"
    ))]);
    let agent = Agent::new(deep(&server), Vec::new());
    let events = run(&agent, "Say hello").await;
    let [
        Event::AgentStart,
        Event::TurnStart { index: 0 },
        Event::MessageStart { message: start },
        Event::MessageDelta {
            delta: reasoning_delta,
            reasoning: true,
        },
        Event::MessageDelta {
            delta: first,
            reasoning: false,
        },
        Event::MessageDelta {
            delta: second,
            reasoning: false,
        },
        Event::MessageEnd { message: complete },
        Event::TurnEnd {
            index: 0,
            tool_calls: 0,
            usage: turn_usage,
        },
        Event::AgentEnd {
            turns: 1,
            tool_calls: 0,
            usage,
        },
    ] = events.as_slice()
    else {
        panic!("{events:?}")
    };
    assert_eq!(start.role, "assistant");
    assert_eq!(reasoning_delta, "Plan");
    assert_eq!(first, "Hello");
    assert_eq!(second, " world");
    assert_eq!(complete.reasoning_content, "Plan");
    assert_eq!(complete.content, "Hello world");
    assert!(complete.tool_calls.is_empty());
    assert_eq!(
        *usage,
        Usage {
            prompt_tokens: 5,
            completion_tokens: 2,
            total_tokens: 7,
            ..Usage::default()
        }
    );
    assert_eq!(usage, turn_usage);
    events
}

async fn tool_call(denied: bool) -> Vec<Event> {
    let (dir, tools) = Fixture::new(&[]).build().await;
    std::fs::write(dir.0.join("input.txt"), "fixture text").unwrap();
    let (name, arguments) = if denied {
        tools.bridge.policy.set_workflow(Workflow::PlanAnalyze);
        ("write", r#"{"path":"new.txt","content":"fixture"}"#)
    } else {
        ("read", r#"{"path":"input.txt"}"#)
    };
    let provider = Script::new(vec![
        vec![call("fixture-call", name, arguments), done("tool_calls")],
        answer("done"),
    ]);
    let mut config = provider.config();
    config.tools = Some(tools);
    let events = run(&Agent::new(config, Vec::new()), "use a tool").await;
    let start = position(&events, |event| {
        matches!(event,
            Event::ToolExecStart { call_id, name: actual, args }
                if call_id == "fixture-call" && actual == name && args == arguments
        )
    });
    assert!(matches!(&events[start - 1], Event::MessageEnd { message }
        if message.tool_calls[0].id == "fixture-call"));
    let Event::ToolExecEnd {
        call_id,
        name: actual,
        args,
        result,
        err,
    } = &events[start + 1]
    else {
        panic!("missing paired tool end: {events:?}");
    };
    assert_eq!(
        (call_id.as_str(), actual.as_str(), args.as_str()),
        ("fixture-call", name, arguments)
    );
    assert!(err.is_none());
    if denied {
        assert!(result.starts_with("permission denied"));
        assert!(!dir.0.join("new.txt").exists());
    } else {
        assert!(result.contains("fixture text"));
    }
    assert!(matches!(&events[start + 2], Event::MessageStart { message }
        if message.role == "tool" && message.tool_call_id == "fixture-call"));
    assert!(matches!(&events[start + 3], Event::MessageEnd { message }
        if message.role == "tool" && message.tool_call_id == "fixture-call"
            && message.content == if denied { format!("tool error: {result}") } else { result.clone() }));
    let turn_starts: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::TurnStart { index } => Some(*index),
            _ => None,
        })
        .collect();
    let turn_ends: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::TurnEnd {
                index, tool_calls, ..
            } => Some((*index, *tool_calls)),
            _ => None,
        })
        .collect();
    assert_eq!(turn_starts, [0, 1]);
    assert_eq!(turn_ends, [(0, 1), (1, 0)]);
    assert!(matches!(
        events.last(),
        Some(Event::AgentEnd {
            turns: 2,
            tool_calls: 1,
            ..
        })
    ));
    events
}

async fn plan_decisions() -> Vec<Event> {
    let fixture = Fixture::new(&["approve", "feedback", "esc"]);
    let bridge = fixture.bridge.clone();
    bridge.policy.set_workflow(Workflow::PlanAnalyze);
    let (_dir, tools) = fixture.build().await;
    let proposal = r#"{"problem":"change of approach","steps":["three"]}"#;
    let provider = Script::new(vec![
        vec![
            call("approved", "propose", PROPOSAL),
            call("start", "plan", START),
            done("tool_calls"),
        ],
        answer("Plan approved."),
        vec![call("adjusted", "propose", proposal), done("tool_calls")],
        answer("I will revise the proposal."),
        vec![call("cancelled", "propose", proposal), done("tool_calls")],
        answer("Plan cancelled."),
    ]);
    let mut config = provider.config();
    config.tools = Some(tools);
    let agent = Agent::new(config, Vec::new());

    let approved = run(&agent, "Propose a plan").await;
    assert_eq!(bridge.policy.workflow(), Workflow::PlanExecute);
    let approval = position(&approved, |event| {
        matches!(event,
            Event::PlanProposalApproved { steps } if steps == &["one", "two"]
        )
    });
    assert!(
        matches!(&approved[approval - 1], Event::PlanStepUpdated { steps, current_idx: -1 }
        if steps.len() == 2 && steps.iter().all(|step| step.status == Status::Pending))
    );
    assert!(
        matches!(&approved[approval + 1], Event::ToolExecEnd { call_id, name, err: None, .. }
        if call_id == "approved" && name == "propose")
    );
    let start = position(&approved, |event| {
        matches!(event,
            Event::PlanStepUpdated { steps, current_idx: 0 }
                if steps[0].text == "one" && steps[0].status == Status::InProgress
        )
    });
    assert!(start > approval);
    assert!(
        matches!(&approved[start + 1], Event::ToolExecEnd { call_id, err: None, .. } if call_id == "start")
    );

    let adjusted = run(&agent, "Ask about a different plan").await;
    assert_eq!(bridge.policy.workflow(), Workflow::PlanAnalyze);
    assert_eq!(bridge.plan.snapshot().1, Some(0));
    let adjust = position(&adjusted, |event| {
        matches!(event,
            Event::PlanProposalAdjustRequested { feedback } if feedback == "try again"
        )
    });
    assert!(
        matches!(&adjusted[adjust + 1], Event::ToolExecEnd { call_id, err: None, .. } if call_id == "adjusted")
    );

    let cancelled = run(&agent, "Try the new plan").await;
    assert_eq!(bridge.policy.workflow(), Workflow::None);
    assert!(bridge.plan.snapshot().0.is_empty());
    let cancel = position(&cancelled, |event| {
        matches!(event, Event::PlanProposalCancelled)
    });
    assert!(
        matches!(&cancelled[cancel - 1], Event::PlanStepUpdated { steps, current_idx: -1 } if steps.is_empty())
    );
    assert!(
        matches!(&cancelled[cancel + 1], Event::ToolExecEnd { call_id, err: None, .. } if call_id == "cancelled")
    );
    [approved, adjusted, cancelled].concat()
}

async fn unconfirmed_call() -> Vec<Event> {
    let provider = Script::new(vec![vec![call("orphan", "write", "{}"), done("stop")]]);
    let agent = Agent::new(provider.config(), Vec::new());
    let events = run(&agent, "Check tool confirmation").await;
    assert!(
        matches!(events.last(), Some(Event::ErrorEvent { err }) if err.contains("finish_reason"))
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::ToolExecStart { .. } | Event::TurnEnd { .. }))
    );
    let history = agent.messages();
    assert_eq!(history.len(), 1);
    assert!(history[0].tool_calls.is_empty());
    events
}

const THINK_ARGS: &str = r#"{ "task": "Compare document layouts" }"#;
const CHUNKS: usize = 96;

fn start_think() -> Reply {
    let tool_calls = json!([{
        "index": 0, "id": "thought", "type": "function",
        "function": {"name": "think", "arguments": THINK_ARGS}
    }]);
    let delta =
        json!({"choices":[{"delta":{"tool_calls":tool_calls},"finish_reason":"tool_calls"}]});
    sse(&format!("data: {delta}\n\ndata: [DONE]\n\n"))
}

fn think_chunks() -> Reply {
    let chunks = (0..CHUNKS)
        .map(|index| {
            let delta = if index % 2 == 0 {
                json!({"reasoning_content":format!("reasoning-{index}\n")})
            } else {
                json!({"content":format!("text-{index}\n")})
            };
            format!("data: {}\n\n", json!({"choices":[{"delta":delta}]}))
        })
        .chain([
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
                .into(),
        ])
        .collect();
    Reply::Sse {
        chunks,
        delay_ms: 0,
    }
}

async fn think_agent(server: &MockHttp) -> (tools::Dir, Agent) {
    let mut config = deep(server);
    let arbitrate_agent::Lane::DeepSeek(client) = &config.lane else {
        unreachable!()
    };
    let mut fixture = Fixture::new(&[]);
    fixture.deps.deepseek = Some(DeepSeekTools {
        client: client.clone(),
        cost: None,
        fim_model: String::new(),
        think_settings: Arc::new(think::Settings::default),
    });
    let (dir, tools) = fixture.build().await;
    config.tools = Some(tools);
    (dir, Agent::new(config, Vec::new()))
}

async fn until_tool_started(events: &mut mpsc::Receiver<Event>) -> Vec<Event> {
    timeout(DEADLINE, async {
        let mut prefix = Vec::new();
        while let Some(event) = events.recv().await {
            let started = matches!(&event, Event::ToolExecStart { call_id, name, args }
                if call_id == "thought" && name == "think" && args == THINK_ARGS);
            prefix.push(event);
            if started {
                return prefix;
            }
        }
        panic!("think did not start: {prefix:?}");
    })
    .await
    .unwrap()
}

async fn until_full(events: &mpsc::Receiver<Event>) {
    timeout(DEADLINE, async {
        while events.capacity() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("bounded event queue reached capacity");
}

async fn streaming_think() -> Vec<Event> {
    let server = MockHttp::start(vec![
        start_think(),
        think_chunks(),
        response("Delivered.", "stop"),
    ]);
    let (_dir, agent) = think_agent(&server).await;
    let (_source, cancel) = CancelSource::new();
    let mut receiver = agent.prompt("Think through the layout", cancel).unwrap();
    let mut events = until_tool_started(&mut receiver).await;
    let first_delta = events.len();
    until_full(&receiver).await;
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    timeout(DEADLINE, async {
        while let Some(event) = receiver.recv().await {
            events.push(event);
        }
    })
    .await
    .unwrap();

    let end = first_delta + CHUNKS;
    for (index, event) in events[first_delta..end].iter().enumerate() {
        let reasoning = index % 2 == 0;
        let prefix = if reasoning { "reasoning" } else { "text" };
        assert_eq!(
            event,
            &Event::ToolDelta {
                call_id: "thought".into(),
                name: "think".into(),
                delta: format!("{prefix}-{index}\n"),
                reasoning,
            }
        );
    }
    assert!(
        matches!(&events[end], Event::ToolExecEnd { call_id, name, args, err: None, result }
        if call_id == "thought" && name == "think" && args == THINK_ARGS
            && result.contains("reasoning-94") && result.contains("text-95"))
    );
    assert!(matches!(
        events.last(),
        Some(Event::AgentEnd {
            turns: 2,
            tool_calls: 1,
            ..
        })
    ));
    assert_eq!(
        body(&server, 1)["messages"][1]["content"],
        "Compare document layouts"
    );
    assert_eq!(server.requests.lock().unwrap().len(), 3);
    events
}

#[tokio::test]
async fn streaming_think_between_tool_events() {
    streaming_think().await;
}

#[tokio::test]
async fn dropping_a_full_think_event_receiver_releases_the_prompt() {
    let server = MockHttp::start(vec![start_think(), think_chunks()]);
    let (_dir, agent) = think_agent(&server).await;
    let (_source, cancel) = CancelSource::new();
    let mut receiver = agent.prompt("Think through the layout", cancel).unwrap();
    until_tool_started(&mut receiver).await;
    until_full(&receiver).await;
    drop(receiver);
    timeout(DEADLINE, agent.wait_idle()).await.unwrap();
    let history = agent.messages();
    assert_eq!(history.len(), 3);
    assert_eq!(history[2].role, "tool");
    assert_eq!(history[2].tool_call_id, "thought");
    assert!(history[2].content.starts_with("tool error: "));
    assert!(history[2].content.contains("cancell"));
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

struct WaitForFirstCancellation(AtomicBool);

impl Observer<PreTurnEvent> for WaitForFirstCancellation {
    fn observe<'a>(
        &'a self,
        _: &'a PreTurnEvent,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ()> {
        let wait = !self.0.swap(true, Ordering::SeqCst);
        Box::pin(async move {
            if wait {
                cancel
                    .expect("a prompt has a cancellation signal")
                    .cancelled()
                    .await;
            }
        })
    }
}

#[tokio::test]
async fn prompt_scoped_emission_survives_close() {
    let provider = Script::new(vec![answer("Next prompt only")]);
    let mut config = provider.config();
    config.hooks.register_pre_turn(
        "pause first prompt",
        Arc::new(WaitForFirstCancellation(AtomicBool::new(false))),
    );
    let agent = Arc::new(Agent::new(config, Vec::new()));
    let synthetic = Event::PlanProposalAdjustRequested {
        feedback: "active prompt sentinel".into(),
    };
    let (_source, cancel) = CancelSource::new();
    timeout(DEADLINE, agent.emit_event(synthetic.clone()))
        .await
        .unwrap();
    let mut receiver = agent.prompt("First prompt", cancel.clone()).unwrap();
    assert!(agent.prompt("Concurrent prompt", cancel).is_err());
    timeout(DEADLINE, async {
        assert_eq!(receiver.recv().await.unwrap(), Event::AgentStart);
        assert_eq!(
            receiver.recv().await.unwrap(),
            Event::TurnStart { index: 0 }
        );
        agent.emit_event(synthetic.clone()).await;
        assert_eq!(receiver.recv().await.unwrap(), synthetic);
    })
    .await
    .unwrap();

    let mut emissions = JoinSet::new();
    for _ in 0..receiver.max_capacity() * 2 {
        let agent = agent.clone();
        emissions.spawn(async move {
            agent.emit_event(Event::PlanProposalCancelled).await;
        });
    }
    until_full(&receiver).await;
    drop(receiver);
    timeout(DEADLINE, async {
        while let Some(result) = emissions.join_next().await {
            result.unwrap();
        }
        agent.wait_idle().await;
        agent.emit_event(synthetic.clone()).await;
    })
    .await
    .unwrap();

    let events = run(&agent, "Second prompt").await;
    assert_eq!(events[0], Event::AgentStart);
    assert!(matches!(
        events.last(),
        Some(Event::AgentEnd { turns: 1, .. })
    ));
    assert!(
        !events
            .iter()
            .any(|event| *event == synthetic || matches!(event, Event::PlanProposalCancelled))
    );
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

fn position(events: &[Event], predicate: impl Fn(&Event) -> bool) -> usize {
    events
        .iter()
        .position(predicate)
        .unwrap_or_else(|| panic!("event missing: {events:?}"))
}
