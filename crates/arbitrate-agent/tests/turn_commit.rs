#[path = "support/http.rs"]
mod http;
mod support;
#[path = "support/tools.rs"]
mod tools;
use arbitrate_agent::{
    Event,
    session::{SessionBuilder, Storage},
};
use arbitrate_core::paths::Paths;
use arbitrate_state::session::{Session, Store};
use arbitrate_tools::{cancel::CancelSource, permission::Preference};
use support::*;
use tools::Dir;
#[tokio::test]
async fn slow_consumer_cannot_commit_next_turn() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let session = Session::new("model", "", "", false, false).unwrap();
    let id = session.id.clone();
    let script = Script::new(vec![
        vec![call("t", "missing", "{}"), done("tool_calls")],
        answer("completed"),
    ]);
    let cfg = script.config();
    let (_src, cancel) = CancelSource::new();
    let rt = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Ask, "date")
        .unwrap()
        .start(Storage::Save(store.create(session).unwrap()), &cancel)
        .await
        .unwrap();
    let mut rx = rt.agent.prompt("hello", cancel.clone()).unwrap();
    rt.agent.wait_idle().await;
    let mut turns = vec![];
    while let Some(e) = rx.recv().await {
        if let Event::TurnEnd { index, .. } = e {
            turns.push(index)
        }
    }
    assert_eq!(turns, [0, 1]);
    let saved = store.load(&id).unwrap().session;
    assert_eq!(saved.committed_message_count, 4);
    assert_eq!(saved.turns, 2);
    assert_eq!(saved.tool_calls, 1);
    assert_eq!(saved.usage.total_tokens, 14);
    assert_eq!(saved.messages[2].tool_call_id, "t");
    assert!(saved.messages.iter().all(|m| m.role != "system"));
    assert_eq!(&rt.agent.messages()[1..], saved.messages);
    assert!(!saved.system_prompt.is_empty());
    assert!(rt.shutdown().await.is_empty());
    let resumed = store.open_for_resume(&id).unwrap().writer;
    let second = Script::new(vec![answer("again")]);
    let rt = SessionBuilder::new(&paths, &dir.0, second.config(), Preference::Ask, "date")
        .unwrap()
        .start(Storage::Save(resumed), &cancel)
        .await
        .unwrap();
    run(&rt.agent, "next").await;
    let saved = store.load(&id).unwrap().session;
    assert_eq!(saved.messages.len(), 6);
    assert_eq!(saved.usage.total_tokens, 21);
    assert_eq!(saved.turns, 3);
    assert_eq!(rt.tracker.cumulative(), saved.usage);
    rt.shutdown().await;
}
#[tokio::test]
async fn prediction_is_saved_after_the_assistant_commit() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let session = Session::new("deepseek-flash", "", "", false, false).unwrap();
    let id = session.id.clone();
    let server = http::MockHttp::start(vec![
        http::response("Which language?", "stop"),
        http::Reply::Json {
            status: 200,
            body: r#"{"choices":[{"message":{"role":"assistant","content":"Use Rust"}}]}"#.into(),
        },
    ]);
    let (_source, c) = CancelSource::new();
    let mut rt = SessionBuilder::new(&paths, &dir.0, http::deep(&server), Preference::Ask, "date")
        .unwrap()
        .start(Storage::Save(store.create(session).unwrap()), &c)
        .await
        .unwrap();
    run(&rt.agent, "hi").await;
    assert_eq!(store.load(&id).unwrap().session.messages.len(), 2);
    assert_eq!(rt.agent.predict_next(&c).await.unwrap(), "Use Rust");
    assert_eq!(
        store.load(&id).unwrap().session.messages[1].predicted_next,
        "Use Rust"
    );
    rt.shutdown().await;
}

#[tokio::test]
async fn failed_append_requires_reopening_before_another_prompt() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let session = Session::new("model", "", "", false, false).unwrap();
    let id = session.id.clone();
    let script = Script::new(vec![answer("saved"), answer("lost")]);
    let (_source, c) = CancelSource::new();
    let rt = SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Ask, "date")
        .unwrap()
        .start(Storage::Save(store.create(session).unwrap()), &c)
        .await
        .unwrap();
    run(&rt.agent, "first").await;
    let file = store.dir().join(format!("{id}.jsonl"));
    let backup = file.with_extension("backup");
    std::fs::rename(&file, &backup).unwrap();
    let events = run(&rt.agent, "second").await;
    std::fs::rename(&backup, &file).unwrap();
    assert!(matches!(events.last(), Some(Event::ErrorEvent { .. })));
    assert!(!events.iter().any(|e| matches!(e, Event::TurnEnd { .. })));
    assert!(rt.agent.prompt("third", c).is_err());
    assert!(!rt.shutdown().await.is_empty());
    assert_eq!(script.requests.lock().unwrap().len(), 2);
    let saved = store.load(&id).unwrap().session;
    assert_eq!(saved.turns, 1);
    assert_eq!(saved.messages.last().unwrap().content, "saved");
}
#[tokio::test]
async fn shutdown_releases_a_stalled_presentation_channel() {
    use tokio::time::{Duration, timeout};
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let script = Script::new(vec![
        (0..150)
            .map(|_| arbitrate_llm::Event::TextDelta("x".into()))
            .collect(),
    ]);
    let (_source, c) = CancelSource::new();
    let rt = SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Ask, "date")
        .unwrap()
        .start(Storage::Memory(None), &c)
        .await
        .unwrap();
    let rx = rt.agent.prompt("question", c).unwrap();
    timeout(Duration::from_secs(2), async {
        while rx.capacity() > 0 {
            tokio::task::yield_now().await
        }
    })
    .await
    .unwrap();
    timeout(Duration::from_secs(2), rt.shutdown())
        .await
        .unwrap();
    assert!(rx.is_closed());
}

use arbitrate_agent::hooks::*;
use arbitrate_tools::{askuser, cancel::CancelSignal, permission::Workflow, tools::plan};
use std::sync::{Arc, Mutex};
struct Rewrite;
impl PreToolUseHook for Rewrite {
    fn on_pre_tool_use<'a>(
        &'a self,
        input: PreToolUseIn<'a>,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PreToolUseOut, HookError>> {
        Box::pin(async move {
            Ok(PreToolUseOut {
                deny: String::new(),
                args: Some(
                    if input.name == "propose" {
                        tools::PROPOSAL
                    } else {
                        tools::START
                    }
                    .into(),
                ),
            })
        })
    }
}
struct Applied(&'static str, tokio::sync::Notify);
impl Observer<PostToolUseEvent> for Applied {
    fn observe<'a>(
        &'a self,
        event: &'a PostToolUseEvent,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if event.call_id == self.0 {
                assert!(event.error.is_none(), "{event:?}");
                self.1.notify_one();
                cancel.unwrap().cancelled().await;
            }
        })
    }
}
#[tokio::test]
async fn restart_keeps_cost_and_plan_at_one_boundary() {
    use tokio::time::{Duration, timeout};
    for (at, close_rx) in [("proposal", false), ("step", true)] {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let store = Store::at(paths.sessions()).unwrap();
        let session = Session::new("model", "", "", true, false).unwrap();
        let id = session.id.clone();
        let script = Script::new(vec![vec![
            call("proposal", "propose", "{}"),
            call("step", "plan", "{}"),
            call("last", "plan", "{}"),
            done("tool_calls"),
        ]]);
        let (source, c) = CancelSource::new();
        let mut b =
            SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Ask, "date").unwrap();
        b.policy.set_workflow(Workflow::PlanAnalyze);
        b.ask_user = Arc::new(askuser::Policy::new(askuser::Mode::Ask));
        b.ask_user
            .set_batch_callback(Some(Arc::new(tools::Picker(Mutex::new(
                vec!["approve_batch"].into(),
            )))));
        let barrier = Arc::new(Applied(at, Default::default()));
        b.config
            .hooks
            .register_pre_tool_use("rewrite", Arc::new(Rewrite));
        b.config
            .hooks
            .register_post_tool_use("applied", barrier.clone());
        let rt = b
            .start(Storage::Save(store.create(session).unwrap()), &c)
            .await
            .unwrap();
        let mut rx = rt.agent.prompt("start", c).unwrap();
        timeout(Duration::from_secs(3), barrier.1.notified())
            .await
            .unwrap();
        if close_rx {
            drop(rx)
        } else {
            source.cancel();
            let mut seen = 0;
            while let Some(e) = rx.recv().await {
                if matches!(e, Event::TurnEnd { .. }) {
                    seen += 1
                }
            }
            assert_eq!(seen, 1);
        }
        timeout(Duration::from_secs(3), rt.agent.wait_idle())
            .await
            .unwrap();
        assert!(!rt.bridge.policy.pre_approved());
        assert_eq!(script.requests.lock().unwrap().len(), 1);
        let saved = store.load(&id).unwrap().session;
        assert_eq!(
            (saved.turns, saved.tool_calls, saved.committed_message_count),
            (1, 3, 5)
        );
        assert!(
            saved.messages[1]
                .tool_calls
                .iter()
                .all(|t| t.arguments == "{}")
        );
        for (i, id) in ["proposal", "step", "last"].into_iter().enumerate() {
            assert_eq!(saved.messages[i + 2].tool_call_id, id)
        }
        assert!(
            saved.messages[2]
                .content
                .contains(r#"[plan: replay v1] {"steps":["one","two"]}"#)
        );
        assert!(saved.messages[4].content.starts_with("tool error: "));
        let replay = plan::reconstruct_workflow(&saved.messages);
        assert_eq!(replay.decision, plan::RecoveryDecision::Execute);
        assert_eq!(replay.active, (at == "step").then_some(0));
        let snapshot = rt.bridge.plan.snapshot();
        assert_eq!(snapshot, (replay.steps, replay.active));
        assert_eq!(saved.usage, rt.tracker.cumulative());
        assert_eq!(saved.cumulative_cost_usd, rt.tracker.cumulative_cost());
        rt.shutdown().await;
        let (_source, c) = CancelSource::new();
        let rt = SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Ask, "date")
            .unwrap()
            .start(
                Storage::Save(store.open_for_resume(&id).unwrap().writer),
                &c,
            )
            .await
            .unwrap();
        assert_eq!(rt.bridge.policy.workflow(), Workflow::PlanExecute);
        assert_eq!(rt.bridge.plan.snapshot(), snapshot);
        assert!(!rt.bridge.policy.pre_approved());
        assert_eq!(rt.tracker.cumulative(), saved.usage);
        assert_eq!(rt.tracker.cumulative_cost(), saved.cumulative_cost_usd);
        rt.shutdown().await;
    }
}

#[tokio::test]
async fn failed_snapshot_after_appends_recovers_only_committed_prefix() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let session = Session::new("model", "", "", false, false).unwrap();
    let id = session.id.clone();
    let script = Script::new(vec![
        answer("kept"),
        vec![call("f", "missing", "{}"), done("tool_calls")],
        answer("must not run"),
    ]);
    let (_source, c) = CancelSource::new();
    let rt = SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Ask, "date")
        .unwrap()
        .start(Storage::Save(store.create(session).unwrap()), &c)
        .await
        .unwrap();
    rt.tracker.record_flat_cost(0.25);
    run(&rt.agent, "first").await;
    let before = store.load(&id).unwrap().session;
    assert!(before.cumulative_cost_usd >= 0.25);
    // Fail header validation inside save_atomic_at, after all three appends.
    rt.tracker.record_flat_cost(f64::NAN);
    let events = run(&rt.agent, "second").await;
    assert!(matches!(events.last(),Some(Event::ErrorEvent{err}) if err.contains("finite")));
    assert_eq!(script.requests.lock().unwrap().len(), 2);
    assert_eq!(
        std::fs::read_to_string(store.dir().join(format!("{id}.jsonl")))
            .unwrap()
            .lines()
            .count(),
        6
    );
    assert!(!rt.shutdown().await.is_empty());
    let reopened = store.open_for_resume(&id).unwrap().writer;
    assert_eq!(reopened.session(), &before);
}

#[tokio::test]
async fn failed_prediction_publish_leaves_final_answer_intact() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let session = Session::new("deepseek-flash", "", "", false, false).unwrap();
    let id = session.id.clone();
    let server = http::MockHttp::start(vec![
        http::response("Which language?", "stop"),
        http::Reply::Json {
            status: 200,
            body: r#"{"choices":[{"message":{"role":"assistant","content":"Rust"}}]}"#.into(),
        },
    ]);
    let (_source, c) = CancelSource::new();
    let mut rt = SessionBuilder::new(&paths, &dir.0, http::deep(&server), Preference::Ask, "date")
        .unwrap()
        .start(Storage::Save(store.create(session).unwrap()), &c)
        .await
        .unwrap();
    run(&rt.agent, "first").await;
    let before = store.load(&id).unwrap().session;
    let file = store.dir().join(format!("{id}.jsonl"));
    let backup = file.with_extension("backup");
    std::fs::rename(&file, &backup).unwrap();
    std::fs::create_dir(&file).unwrap();
    let failed = rt.agent.predict_next(&c).await;
    std::fs::remove_dir(&file).unwrap();
    std::fs::rename(&backup, &file).unwrap();
    assert!(failed.is_err());
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    assert!(
        rt.agent
            .messages()
            .last()
            .unwrap()
            .predicted_next
            .is_empty()
    );
    rt.shutdown().await;
    assert_eq!(
        store.open_for_resume(&id).unwrap().writer.session(),
        &before
    );
}

#[tokio::test]
async fn cancellation_mid_response_keeps_other_sessions_live() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let session = Session::new("model", "", "", false, false).unwrap();
    let id = session.id.clone();
    let script = Script::new(vec![
        (0..150)
            .map(|_| arbitrate_llm::Event::TextDelta("partial".into()))
            .collect(),
    ]);
    let other = Script::new(vec![answer("other")]);
    let (source, c) = CancelSource::new();
    let (_other, other_cancel) = CancelSource::new();
    let rt = SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Ask, "date")
        .unwrap()
        .start(Storage::Save(store.create(session).unwrap()), &c)
        .await
        .unwrap();
    let independent = SessionBuilder::new(&paths, &dir.0, other.config(), Preference::Ask, "date")
        .unwrap()
        .start(Storage::Memory(None), &other_cancel)
        .await
        .unwrap();
    let mut rx = rt.agent.prompt("cancel", c.clone()).unwrap();
    while !matches!(rx.recv().await.unwrap(), Event::MessageDelta { .. }) {}
    assert!(rt.agent.prompt("concurrent", c).is_err());
    source.cancel();
    let mut terminal = None;
    while let Some(e) = rx.recv().await {
        assert!(!matches!(
            e,
            Event::MessageEnd { .. } | Event::TurnEnd { .. }
        ));
        terminal = Some(e);
    }
    assert!(matches!(terminal, Some(Event::AgentEnd { turns: 0, .. })));
    assert!(rt.tracker.turns().is_empty());
    rt.shutdown().await;
    assert_eq!(store.load(&id).unwrap().session.committed_message_count, 0);
    let events = run(&independent.agent, "unaffected").await;
    assert!(matches!(
        events.last(),
        Some(Event::AgentEnd { turns: 1, .. })
    ));
    independent.shutdown().await;
}

#[tokio::test]
async fn uncommitted_prefix_after_cancelled_turn_commits_on_next_prompt() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct CommitOnce(Arc<AtomicBool>);
    impl PrePromptHook for CommitOnce {
        fn on_pre_prompt<'a>(
            &'a self,
            _: PrePromptIn<'a>,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, Result<PrePromptOut, HookError>> {
            let done = self.0.load(Ordering::Acquire);
            let flag = self.0.clone();
            Box::pin(async move {
                if done {
                    return Ok(PrePromptOut::default());
                }
                Ok(PrePromptOut {
                    prepend: vec!["<context source=\"memory.index\">snapshot</context>".into()],
                    on_commit: Some(Box::new(move || flag.store(true, Ordering::Release))),
                    ..PrePromptOut::default()
                })
            })
        }
    }

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let session = Session::new("model", "", "", false, false).unwrap();
    let id = session.id.clone();
    let script = Script::new(vec![
        (0..150)
            .map(|_| arbitrate_llm::Event::TextDelta("cancelled".into()))
            .collect(),
        answer("first ok"),
        (0..150)
            .map(|_| arbitrate_llm::Event::TextDelta("cont cancelled".into()))
            .collect(),
        answer("second ok"),
    ]);
    let mut cfg = script.config();
    cfg.auto_continue = true;
    cfg.max_turns = 2;
    cfg.hooks.register_pre_prompt(
        "once",
        Arc::new(CommitOnce(Arc::new(AtomicBool::new(false)))),
    );
    let (source1, c1) = CancelSource::new();
    let rt = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Ask, "date")
        .unwrap()
        .start(Storage::Save(store.create(session).unwrap()), &c1)
        .await
        .unwrap();

    // Prompt 1: prepend + user1 appended, model stream cancelled before Turn 0 commits.
    let mut rx = rt.agent.prompt("first", c1).unwrap();
    while !matches!(rx.recv().await.unwrap(), Event::MessageDelta { .. }) {}
    source1.cancel();
    while rx.recv().await.is_some() {}
    rt.agent.wait_idle().await;
    assert_eq!(store.load(&id).unwrap().session.committed_message_count, 0);

    // Prompt 2: Turn 0 succeeds (committing prepend + user1 + user2 + assistant),
    // then auto_continue appends "continue", and Turn 1 is cancelled mid-stream.
    let (source2, c2) = CancelSource::new();
    let mut rx = rt.agent.prompt("second", c2).unwrap();
    let mut saw_turn_end = false;
    while let Some(ev) = rx.recv().await {
        match ev {
            Event::TurnEnd { index: 0, .. } => saw_turn_end = true,
            Event::MessageDelta { .. } if saw_turn_end => {
                source2.cancel();
                break;
            }
            _ => {}
        }
    }
    while rx.recv().await.is_some() {}
    rt.agent.wait_idle().await;
    let after_second = store.load(&id).unwrap().session;
    assert_eq!(after_second.turns, 1);
    assert_eq!(after_second.committed_message_count, 4);
    assert!(after_second.messages[0].content.contains("snapshot"));
    assert!(after_second.messages[1].content.starts_with("first"));
    assert!(after_second.messages[2].content.starts_with("second"));
    assert_eq!(after_second.messages[3].content, "first ok");

    // Prompt 3: Turn 0 succeeds and must include the uncommitted "continue" from Prompt 2.
    let (_source3, c3) = CancelSource::new();
    let mut rx = rt.agent.prompt("third", c3).unwrap();
    let mut saw_first_turn = false;
    while let Some(ev) = rx.recv().await {
        if matches!(ev, Event::TurnEnd { .. }) {
            saw_first_turn = true;
            break;
        }
    }
    assert!(saw_first_turn);
    rt.agent.cancel();
    while rx.recv().await.is_some() {}
    rt.agent.wait_idle().await;
    let saved = store.load(&id).unwrap().session;
    assert_eq!(saved.turns, 2);
    assert_eq!(saved.committed_message_count, 7);
    assert!(saved.messages[4].content.starts_with("continue"));
    assert!(saved.messages[5].content.starts_with("third"));
    assert_eq!(saved.messages[6].content, "second ok");
    assert!(rt.shutdown().await.is_empty());
    let reopened = store.open_for_resume(&id).unwrap().writer;
    assert_eq!(reopened.session().messages, saved.messages);
}
