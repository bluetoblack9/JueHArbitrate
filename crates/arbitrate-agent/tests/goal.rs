#[path = "support/http.rs"]
mod http;
mod support;
#[path = "support/tools.rs"]
mod tools;

use arbitrate_agent::{
    Agent, Lane,
    agent::{Turn, TurnSink},
    goal::{
        AgentWorker, Caps, DeepSeekJudge, Driver, Judge, StopReason, TurnResult, Verdict, Worker,
    },
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use serde_json::json;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

struct Turns {
    results: Mutex<VecDeque<Result<TurnResult, String>>>,
    directives: Mutex<Vec<String>>,
}

impl Turns {
    fn new(results: impl IntoIterator<Item = Result<TurnResult, String>>) -> Self {
        Self {
            results: Mutex::new(results.into_iter().collect()),
            directives: Mutex::default(),
        }
    }
}

impl Worker for &Turns {
    async fn run_turn(&self, directive: &str, _: &CancelSignal) -> Result<TurnResult, String> {
        self.directives.lock().unwrap().push(directive.into());
        self.results.lock().unwrap().pop_front().unwrap()
    }
}

struct Verdicts(Mutex<VecDeque<Result<Verdict, String>>>);

impl Verdicts {
    fn new(verdicts: impl IntoIterator<Item = Result<Verdict, String>>) -> Self {
        Self(Mutex::new(verdicts.into_iter().collect()))
    }
}

impl Judge for &Verdicts {
    async fn judge(&self, _: &str, _: &TurnResult, _: &CancelSignal) -> Result<Verdict, String> {
        self.0.lock().unwrap().pop_front().unwrap()
    }
}

fn turn(tool_calls: usize, tokens: i64) -> Result<TurnResult, String> {
    Ok(TurnResult {
        text: "work".into(),
        tool_calls,
        tokens,
    })
}

fn verdict(met: bool, reason: &str, hint: &str) -> Result<Verdict, String> {
    Ok(Verdict {
        met,
        reason: reason.into(),
        hint: hint.into(),
    })
}

#[tokio::test]
async fn driver_stop_order_and_trace() {
    let (_source, signal) = CancelSource::new();
    for (final_met, budget, expected) in [
        (true, 250, StopReason::Met),
        (false, 250, StopReason::TokenBudget),
        (false, 0, StopReason::Stalled),
    ] {
        let worker = Turns::new([turn(0, 100), turn(0, 100), turn(0, 100)]);
        let judge = Verdicts::new([
            verdict(false, "keep going", "run checks"),
            Err("bad reply".into()),
            verdict(final_met, "last verdict", ""),
        ]);
        let driver = Driver::new(
            &worker,
            &judge,
            Caps {
                max_turns: 3,
                stall_limit: 3,
                token_budget: budget,
                ..Caps::default()
            },
        );
        let mut progress = Vec::new();
        let report = driver
            .run("ship it", &signal, |row| progress.push(row.clone()))
            .await;
        assert_eq!(report.condition, "ship it");
        assert_eq!(report.stop, expected);
        assert_eq!(report.met, final_met);
        assert_eq!((report.turns, report.tokens), (3, 300));
        assert_eq!(report.reason, "last verdict");
        assert_eq!(report.trace, progress);
        assert_eq!(
            progress.iter().map(|log| log.turn).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(progress[1].reason, "judge error: bad reply");
        assert_eq!(
            *worker.directives.lock().unwrap(),
            [
                "ship it",
                "The goal is NOT yet met: ship it\nWhy not: keep going\nNext step: run checks\nKeep working toward the goal.",
                "The goal is NOT yet met: ship it\nWhy not: judge error: bad reply\nKeep working toward the goal.",
            ]
        );
    }
}

#[tokio::test]
async fn driver_defaults_reset_stalls_and_stop_at_twenty_five() {
    let (_, signal) = CancelSource::new();
    let worker = Turns::new([
        turn(0, 1),
        turn(0, 1),
        turn(1, 1),
        turn(0, 1),
        turn(0, 1),
        turn(0, 1),
    ]);
    let judge = Verdicts::new((0..6).map(|_| verdict(false, "", "")));
    let defaulted = Caps {
        max_turns: -1,
        stall_limit: -1,
        token_budget: -1,
        ..Caps::default()
    };
    let report = Driver::new(&worker, &judge, defaulted)
        .run("keep", &signal, |_| {})
        .await;
    assert_eq!((report.stop, report.turns), (StopReason::Stalled, 6));
    assert_eq!(
        worker.directives.lock().unwrap()[1],
        "The goal is NOT yet met: keep\nKeep working toward the goal."
    );

    let worker = Turns::new((0..25).map(|_| turn(1, 100)));
    let judge = Verdicts::new((0..25).map(|_| verdict(false, "still trying", "")));
    let report = Driver::new(&worker, &judge, Caps::default())
        .run("keep", &signal, |_| {})
        .await;
    assert_eq!(
        (report.stop, report.turns, report.tokens),
        (StopReason::MaxTurns, 25, 2500)
    );
    assert!(report.reason.is_empty());
}

#[tokio::test]
async fn first_turn_can_finish_and_failed_worker_is_never_judged() {
    let (_, signal) = CancelSource::new();
    let worker = Turns::new([turn(0, 10)]);
    let judge = Verdicts::new([verdict(true, "verified", "")]);
    let report = Driver::new(&worker, &judge, Caps::default())
        .run("condition", &signal, |_| {})
        .await;
    assert_eq!(
        (report.stop, report.tokens, report.trace.len()),
        (StopReason::Met, 10, 1)
    );
    assert_eq!(*worker.directives.lock().unwrap(), ["condition"]);

    let worker = Turns::new([turn(1, 10), Err("boom".into())]);
    let judge = Verdicts::new([verdict(false, "", "")]);
    let mut progress = 0;
    let report = Driver::new(&worker, &judge, Caps::default())
        .run("condition", &signal, |_| progress += 1)
        .await;
    assert_eq!(
        (report.stop, report.turns, report.tokens, progress),
        (StopReason::Error, 2, 10, 1)
    );
    assert_eq!(report.reason, "boom");
}

struct WaitingWorker;

impl Worker for WaitingWorker {
    async fn run_turn(&self, _: &str, signal: &CancelSignal) -> Result<TurnResult, String> {
        signal.cancelled().await;
        Err("worker released".into())
    }
}

struct WaitingJudge;

impl Judge for WaitingJudge {
    async fn judge(
        &self,
        _: &str,
        _: &TurnResult,
        signal: &CancelSignal,
    ) -> Result<Verdict, String> {
        signal.cancelled().await;
        Err("judge released".into())
    }
}

#[tokio::test(start_paused = true)]
async fn driver_cancel_and_timeout() {
    let (source, signal) = CancelSource::new();
    source.cancel();
    let worker = Turns::new([]);
    let judge = Verdicts::new([]);
    let report = Driver::new(&worker, &judge, Caps::default())
        .run("target", &signal, |_| {})
        .await;
    assert_eq!((report.stop, report.turns), (StopReason::Canceled, 0));

    let (source, signal) = CancelSource::new();
    let driver = Driver::new(WaitingWorker, &judge, Caps::default());
    let (report, ()) = tokio::join!(driver.run("target", &signal, |_| {}), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        source.cancel();
    });
    assert_eq!((report.stop, report.turns), (StopReason::Canceled, 0));

    let (_, signal) = CancelSource::new();
    let limit = Duration::from_secs(3);
    let caps = Caps {
        timeout: limit,
        ..Caps::default()
    };
    let report = Driver::new(WaitingWorker, &judge, caps)
        .run("target", &signal, |_| {})
        .await;
    assert_eq!((report.stop, report.turns), (StopReason::Timeout, 0));

    for (max_turns, stop) in [(1, StopReason::MaxTurns), (2, StopReason::Canceled)] {
        let (source, signal) = CancelSource::new();
        let worker = Turns::new([turn(1, 17)]);
        let caps = Caps {
            max_turns,
            ..Caps::default()
        };
        let driver = Driver::new(&worker, WaitingJudge, caps);
        let (report, ()) = tokio::join!(driver.run("target", &signal, |_| {}), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            source.cancel();
        });
        assert_eq!((report.stop, report.turns, report.tokens), (stop, 1, 17));
        assert_eq!(report.trace[0].reason, "judge error: judge released");
    }
}

#[tokio::test]
async fn agent_worker_drains_and_counts() {
    use support::{Script, answer, call, done};

    let script = Script::new(vec![
        vec![
            arbitrate_llm::Event::TextDelta("tool requested".into()),
            call("t", "missing", "{}"),
            done("tool_calls"),
        ],
        answer("final text"),
        // An assistant message with a tool call can have no text.
        vec![call("last", "missing", "{}"), done("tool_calls")],
    ]);
    let mut config = script.config();
    config.auto_continue = true;
    config.max_turns = 3;
    let agent = Agent::new(config, vec![]);
    let (_, signal) = CancelSource::new();
    let result = AgentWorker::new(&agent)
        .run_turn("do work", &signal)
        .await
        .unwrap();
    assert_eq!(
        (result.text.as_str(), result.tool_calls, result.tokens),
        ("final text", 2, 21)
    );
    assert!(!agent.is_active());
    let requests = script.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let continuation = requests[2].messages.last().unwrap();
    assert_eq!(continuation.role, "user");
    assert!(continuation.content.starts_with("continue"));
}

#[tokio::test]
async fn agent_worker_releases_the_producer_on_first_error_and_cancellation() {
    struct FailedCommit;

    impl TurnSink for FailedCommit {
        fn commit(&self, _turn: Turn) -> Result<(), String> {
            Err("second error from sink".into())
        }
    }

    let script = support::Script::new(vec![vec![
        arbitrate_llm::Event::TextDelta("partial".into()),
        support::done("length"),
    ]]);
    let mut config = script.config();
    config.sink = Some(Arc::new(FailedCommit));
    let agent = Agent::new(config, vec![]);
    let (_, signal) = CancelSource::new();
    let error = AgentWorker::new(&agent)
        .run_turn("work", &signal)
        .await
        .unwrap_err();
    assert!(error.contains("response truncated"), "{error}");
    assert!(!agent.is_active());
    assert!(agent.is_commit_failed());

    let agent = Agent::new(script.config(), vec![]);
    let (source, signal) = CancelSource::new();
    source.cancel();
    let report = Driver::new(
        AgentWorker::new(&agent),
        &Verdicts::new([]),
        Caps::default(),
    )
    .run("work", &signal, |_| {})
    .await;
    assert_eq!(report.stop, StopReason::Canceled);
    assert!(
        AgentWorker::new(&agent)
            .run_turn("work", &signal)
            .await
            .is_err()
    );
    assert!(!agent.is_active());
    assert_eq!(script.requests.lock().unwrap().len(), 1);
}

fn judge_response(content: &str) -> http::Reply {
    http::Reply::Json {
        status: 200,
        body: json!({"choices": [{"message": {"role": "assistant", "content": content}}]})
            .to_string(),
    }
}

#[tokio::test]
async fn judge_roundtrip_and_prefix() {
    let server = http::MockHttp::start(vec![
        http::response("Try again?", "stop"),
        judge_response(
            "note\n```json\n{\"met\":false,\"reason\":\"  unfinished \",\"hint\":\" check \"}\n```",
        ),
        http::response("  finished  ", "stop"),
        judge_response(r#"{"met":true,"reason":" confirmed ","hint":null}"#),
    ]);
    let mut config = http::deep(&server);
    config.suggest = false;
    config.system_prompt = "worker system".into();
    let (_project, tool_session) = tools::Fixture::new(&[]).build().await;
    config.tools = Some(tool_session);
    let Lane::DeepSeek(client) = config.lane.clone() else {
        panic!("DeepSeek fixture")
    };
    let mut prior = support::msg("assistant", "Earlier work?");
    prior.predicted_next = "guess never used".into();
    let agent = Agent::new(
        config,
        vec![support::msg("user", "earlier directive"), prior],
    );
    let (_, signal) = CancelSource::new();
    let driver = Driver::new(
        AgentWorker::new(&agent),
        DeepSeekJudge::new(client, "judge-model".into()),
        Caps::default(),
    );
    let report = driver.run("ship target", &signal, |_| {}).await;
    assert_eq!(
        (report.stop, report.turns, report.reason.as_str()),
        (StopReason::Met, 2, "confirmed")
    );
    assert_eq!(server.requests.lock().unwrap().len(), 4);
    let first = http::body(&server, 0);
    let second = http::body(&server, 2);
    let prior = first["messages"].as_array().unwrap();
    let continued = second["messages"].as_array().unwrap();
    assert_eq!(&continued[..prior.len()], prior);
    assert!(!first["tools"].as_array().unwrap().is_empty());
    {
        let requests = server.requests.lock().unwrap();
        let section = |index: usize, key: &str, next: &str| {
            requests[index]
                .body
                .split_once(key)
                .unwrap()
                .1
                .split_once(next)
                .unwrap()
                .0
        };
        let first_messages = section(0, r#""messages":["#, r#","stream":"#);
        let second_messages = section(2, r#""messages":["#, r#","stream":"#);
        let committed_prefix = first_messages.strip_suffix(']').unwrap();
        assert!(second_messages.starts_with(committed_prefix));
        assert_eq!(
            section(0, r#""tools":"#, r#","stream_options":"#),
            section(2, r#""tools":"#, r#","stream_options":"#)
        );
    }
    assert!(!second.to_string().contains("guess never used"));
    assert!(!second.to_string().contains("STRICT completion judge"));
    assert!(continued.last().unwrap()["content"].as_str().unwrap().starts_with(
        "The goal is NOT yet met: ship target\nWhy not: unfinished\nNext step: check\nKeep working toward the goal."
    ));
    for index in [1, 3] {
        let request = http::body(&server, index);
        assert_eq!(request["model"], "judge-model");
        assert_ne!(request["stream"], true);
        assert!(request.get("tools").is_none());
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        let work = if index == 1 { "Try again?" } else { "finished" };
        assert_eq!(
            messages[1],
            json!({"role":"user","content":format!("GOAL CONDITION:\nship target\n\nLATEST TURN'S WORK (tools run this turn: 0):\n{work}")})
        );
    }
}

#[tokio::test]
async fn judge_accepts_empty_fields_and_rejects_unusable_responses() {
    let server = http::MockHttp::start(vec![
        judge_response(r#"{"met":null,"reason":null}"#),
        judge_response("no object"),
        judge_response("{ invalid }"),
        judge_response(r#"{"met":"yes"}"#),
        http::Reply::Json {
            status: 200,
            body: r#"{"choices":[]}"#.into(),
        },
    ]);
    let Lane::DeepSeek(client) = http::deep(&server).lane else {
        panic!("DeepSeek fixture")
    };
    let judge = DeepSeekJudge::new(client, "judge-model".into());
    let (_, signal) = CancelSource::new();
    let empty = TurnResult {
        text: " \n ".into(),
        tool_calls: 7,
        ..TurnResult::default()
    };
    assert_eq!(
        judge.judge("target", &empty, &signal).await.unwrap(),
        Verdict::default()
    );
    for reason in [
        "no JSON object",
        "not valid JSON",
        "not valid JSON",
        "no choices",
    ] {
        let error = judge.judge("target", &empty, &signal).await.unwrap_err();
        assert!(error.contains(reason), "{error}");
    }
    assert_eq!(
        http::body(&server, 0)["messages"][1]["content"],
        "GOAL CONDITION:\ntarget\n\nLATEST TURN'S WORK (tools run this turn: 7):\n(the latest turn produced no text output)"
    );
}
