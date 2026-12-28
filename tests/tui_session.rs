mod support;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use arbitrate::cli::tui_session::SessionHost;
use arbitrate_agent::{
    AgentConfig, Lane,
    session::{SessionBuilder, SessionRuntime, Storage},
};
use arbitrate_core::{paths::Paths, types::Message};
use arbitrate_llm::{
    ChatRequest, Event, Provider, ProviderError, ProviderFuture, ToolCall as LlmToolCall, TurnDone,
};
use arbitrate_state::session::{Session, Store};
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource},
    permission::{Kind, Preference},
};
use arbitrate_tui::{
    model::{Mode, Startup},
    ports::{AgentHandle, GoalPanelProvider, PredictionToken},
};
use tokio::sync::{Notify, mpsc, watch};

#[derive(Default)]
struct Script {
    requests: Mutex<Vec<ChatRequest>>,
    pause_at: Option<usize>,
    entered: Notify,
    release: Notify,
}

impl Provider for Script {
    fn name(&self) -> &str {
        "fixture"
    }

    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        mut cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        Box::pin(async move {
            let n = {
                let mut requests = self.requests.lock().unwrap();
                requests.push(request.clone());
                requests.len()
            };
            if self.pause_at == Some(n) {
                self.entered.notify_one();
                tokio::select! {
                    _ = self.release.notified() => {}
                    _ = cancel.wait_for(|cancelled| *cancelled) => return Err(ProviderError::Cancelled),
                }
            }
            let (send, receive) = mpsc::channel(2);
            send.try_send(Event::TextDelta("fixture reply".into()))
                .unwrap();
            send.try_send(Event::TurnDone(TurnDone {
                finish_reason: "stop".into(),
                input_tokens: 3,
                output_tokens: 2,
                cached_input_tokens: 0,
            }))
            .unwrap();
            Ok(receive)
        })
    }
}

struct Fixture {
    _root: support::TempRoot,
    paths: Paths,
    cwd: std::path::PathBuf,
    provider: Arc<Script>,
}

impl Fixture {
    fn new(tag: &str, pause_at: Option<usize>) -> Self {
        let root = support::TempRoot::new(tag);
        let cwd = root.project_canonical("project");
        let paths = Paths::from_root(root.path.join("data"));
        let provider = Arc::new(Script {
            pause_at,
            ..Script::default()
        });
        Self {
            _root: root,
            paths,
            cwd,
            provider,
        }
    }

    fn store(&self) -> Store {
        Store::at(self.paths.sessions()).unwrap()
    }

    fn new_storage(&self) -> Storage {
        let session = Session::new(
            "fixture-initial",
            self.cwd.to_str().unwrap(),
            "",
            false,
            false,
        )
        .unwrap();
        Storage::Create {
            store: self.store(),
            session,
        }
    }

    async fn runtime(&self, storage: Storage, cancel: &CancelSignal) -> SessionRuntime {
        let config = AgentConfig::new(Lane::Provider(self.provider.clone()), "fixture-initial");
        SessionBuilder::new(
            &self.paths,
            &self.cwd,
            config,
            Preference::Ask,
            "fixture date",
        )
        .unwrap()
        .start(storage, cancel)
        .await
        .unwrap()
    }

    fn template(&self) -> Startup {
        Startup {
            cwd: self.cwd.clone(),
            interactive: true,
            ..Startup::default()
        }
    }
}

async fn drain(mut events: mpsc::Receiver<arbitrate_agent::Event>) {
    while events.recv().await.is_some() {}
}

#[tokio::test]
async fn review_branch_cancel_during_checkpoint_keeps_parent_writable_for_clear() {
    let fixture = Fixture::new("branch-goal-cancel", None);
    let (_source, signal) = CancelSource::new();
    let runtime = fixture.runtime(fixture.new_storage(), &signal).await;
    let (stop, switching) = CancelSource::new();
    let host = SessionHost::new(
        runtime,
        fixture.template(),
        Some(Arc::new(move |_| {
            stop.cancel();
            None
        })),
    );
    let parent = host.startup().session_id;
    host.set_goal(parent.clone(), "verify".into())
        .await
        .unwrap();
    drain(host.prompt("verify", signal).unwrap()).await;
    host.wait_idle().await;
    assert!(matches!(host.switch("/branch", switching).await, Err(e) if e.contains("cancel")));
    assert_eq!(host.startup().session_id, parent);
    host.set_goal(parent.clone(), String::new()).await.unwrap();
    assert!(host.shutdown().await.is_empty());
    assert!(
        fixture
            .store()
            .load(&parent)
            .unwrap()
            .session
            .goal
            .is_empty()
    );
}

#[tokio::test]
async fn compact_copies_a_persisted_goal_and_branch_starts_without_one() {
    let fixture = Fixture::new("session-goal-compact", None);
    let (_source, signal) = CancelSource::new();
    let Storage::Create { store, mut session } = fixture.new_storage() else {
        unreachable!();
    };
    let condition = "preserve the original goal condition";
    session.goal = condition.into();
    let parent = session.id.clone();
    let writer = store.create(session).unwrap();
    let runtime = fixture.runtime(Storage::Save(writer), &signal).await;
    let host = SessionHost::new(runtime, fixture.template(), None);
    assert_eq!(host.startup().resume_goal, condition);
    drain(
        host.prompt("fixture for compaction", signal.clone())
            .unwrap(),
    )
    .await;
    host.wait_idle().await;

    let (compact, _) = host.switch("/compact", signal.clone()).await.unwrap();
    assert_ne!(compact.session_id, parent);
    assert_eq!(compact.resume_goal, condition);
    assert_eq!(store.load(&parent).unwrap().session.goal, condition);
    assert_eq!(
        store.load(&compact.session_id).unwrap().session.goal,
        condition
    );

    let (branch, _) = host.switch("/branch", signal).await.unwrap();
    assert_ne!(branch.session_id, compact.session_id);
    assert!(branch.resume_goal.is_empty());
    assert!(
        store
            .load(&branch.session_id)
            .unwrap()
            .session
            .goal
            .is_empty()
    );
    assert_eq!(
        store.load(&compact.session_id).unwrap().session.goal,
        condition
    );
    assert!(host.shutdown().await.is_empty());
}

#[tokio::test]
async fn settings_chosen_during_a_turn_apply_before_the_next_submission_and_survive_shutdown() {
    let fixture = Fixture::new("session-settings", Some(1));
    let (_source, signal) = CancelSource::new();
    let runtime = fixture.runtime(fixture.new_storage(), &signal).await;
    let host = SessionHost::new(runtime, fixture.template(), None);
    let id = host.startup().session_id;
    let prefix = host.messages()[0].content.clone();

    let received = host.prompt("one", signal.clone()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), fixture.provider.entered.notified())
        .await
        .unwrap();
    host.set_model("fixture-next").unwrap();
    host.set_effort("high").unwrap();
    host.cycle_mode(Mode::Analyze).unwrap();
    fixture.provider.release.notify_one();
    drain(received).await;
    host.wait_idle().await;
    assert_eq!(host.startup().status.model, "fixture-next");
    assert_eq!(host.startup().status.effort, "high");
    assert_eq!(host.startup().status.mode, Mode::Analyze);
    assert_eq!(host.messages()[0].content, prefix);

    drain(host.prompt("two", signal.clone()).unwrap()).await;
    host.wait_idle().await;
    {
        let requests = fixture.provider.requests.lock().unwrap();
        assert_eq!(requests[0].model, "fixture-initial");
        assert_eq!(requests[1].model, "fixture-next");
    }
    host.set_model("fixture-exit").unwrap();
    host.set_effort("medium").unwrap();
    assert!(host.shutdown().await.is_empty());
    let saved = fixture.store().load(&id).unwrap().session;
    assert_eq!(saved.model, "fixture-exit");
    assert_eq!(saved.effort, "medium");
    assert!(saved.plan);
    assert!(fixture.store().open_for_resume(&id).is_ok());
    assert!(host.shutdown().await.is_empty());
}

#[tokio::test]
async fn branch_publishes_child_identity_after_persistence_and_drops_parent_grants() {
    let fixture = Fixture::new("session-branch", None);
    let (_source, signal) = CancelSource::new();
    let runtime = fixture.runtime(fixture.new_storage(), &signal).await;
    let policy = runtime.policy().clone();
    let host = SessionHost::new(runtime, fixture.template(), None);
    drain(host.prompt("branch fixture", signal.clone()).unwrap()).await;
    host.wait_idle().await;
    let parent = host.startup();
    assert_eq!(parent.counts, Some((1, 0)));
    policy.set_always_allow(Kind::Bash);

    let (child, _) = host.switch("/branch", signal.clone()).await.unwrap();
    assert_ne!(parent.session_id, child.session_id);
    assert_ne!(parent.turn_version, child.turn_version);
    assert_eq!(child.counts, Some((0, 0)));
    assert_eq!(child.history, parent.history);
    assert_eq!(child.usage.cumulative, parent.usage.cumulative);
    assert!(!policy.always_allowed(Kind::Bash));
    assert!(fixture.store().open_for_resume(&parent.session_id).is_ok());
    assert!(fixture.store().open_for_resume(&child.session_id).is_err());
    assert!(
        !host
            .record_prediction(
                PredictionToken {
                    session_id: parent.session_id.clone(),
                    turn_version: parent.turn_version,
                },
                "stale".into(),
                signal.clone()
            )
            .await
            .unwrap()
    );
    assert!(
        host.record_prediction(
            PredictionToken {
                session_id: child.session_id.clone(),
                turn_version: child.turn_version,
            },
            "next".into(),
            signal.clone()
        )
        .await
        .unwrap()
    );
    assert_eq!(host.messages().last().unwrap().predicted_next, "next");
    host.shutdown().await;
    let saved = fixture.store().load(&child.session_id).unwrap().session;
    assert_eq!(saved.parent_id, parent.session_id);
    assert_eq!(saved.messages.last().unwrap().predicted_next, "next");
    assert!(fixture.store().open_for_resume(&child.session_id).is_ok());
}

#[tokio::test]
async fn cancelled_compaction_keeps_parent_and_accepts_a_retry() {
    let fixture = Fixture::new("session-compact", Some(2));
    let (_source, signal) = CancelSource::new();
    let runtime = fixture.runtime(fixture.new_storage(), &signal).await;
    let policy = runtime.policy().clone();
    let host = Arc::new(SessionHost::new(runtime, fixture.template(), None));
    drain(host.prompt("compact fixture", signal.clone()).unwrap()).await;
    host.wait_idle().await;
    let before = host.startup();
    policy.set_always_allow(Kind::Bash);
    let (cancel, command_signal) = signal.child();
    let command = {
        let host = host.clone();
        tokio::spawn(async move { host.switch("/compact", command_signal).await })
    };
    tokio::time::timeout(Duration::from_secs(2), fixture.provider.entered.notified())
        .await
        .unwrap();
    assert_eq!(host.startup().session_id, before.session_id);
    assert_eq!(host.usage(), before.usage);
    assert!(host.prompt("parallel", signal.clone()).is_err());
    cancel.cancel();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), command)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(policy.always_allowed(Kind::Bash));
    assert_eq!(host.startup().history, before.history);

    let (after, _) = host.switch("/compact", signal.clone()).await.unwrap();
    assert_ne!(after.session_id, before.session_id);
    assert_eq!(after.counts, Some((0, 0)));
    assert!(!policy.always_allowed(Kind::Bash));
    host.shutdown().await;
}

#[tokio::test]
async fn no_save_resume_keeps_explicit_zero_counters_then_clears_in_memory() {
    let fixture = Fixture::new("session-resume", None);
    let (_source, signal) = CancelSource::new();
    let mut session = Session::new("fixture-initial", "", "", false, false).unwrap();
    session.messages = vec![Message {
        role: "assistant".into(),
        content: "inherited".into(),
        ..Message::default()
    }];
    session.committed_message_count = 1;
    let runtime = fixture
        .runtime(Storage::Memory(Some(session)), &signal)
        .await;
    let host = SessionHost::new(
        runtime,
        Startup {
            resumed: true,
            ..fixture.template()
        },
        None,
    );
    let before = host.startup();
    assert_eq!(before.counts, Some((0, 0)));
    assert!(before.resumed);
    assert!(
        before
            .history
            .iter()
            .any(|message| message.content == "inherited")
    );
    assert!(host.switch("/branch", signal.clone()).await.is_err());
    let (after, _) = host.switch("/clear", signal).await.unwrap();
    assert_ne!(before.session_id, after.session_id);
    assert!(!after.resumed);
    assert_eq!(after.counts, Some((0, 0)));
    assert!(after.history.iter().all(|message| message.role == "system"));
    assert!(!fixture.paths.root().exists());
    host.shutdown().await;
}

#[tokio::test]
async fn cancel_and_revoke_do_not_block_on_wait_idle_and_branch_revokes_plan_batch() {
    use arbitrate_tools::tools::propose::Sink;
    let fixture = Fixture::new("session-lockfree-batch", Some(1));
    let (_source, signal) = CancelSource::new();
    let runtime = fixture.runtime(fixture.new_storage(), &signal).await;
    let bridge = runtime.bridge.clone();
    let policy = runtime.policy().clone();
    let host = Arc::new(SessionHost::new(runtime, fixture.template(), None));

    // Start a paused turn, kick off wait_idle concurrently, and verify cancel() unblocks it.
    let received = host.prompt("turn one", signal.clone()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), fixture.provider.entered.notified())
        .await
        .unwrap();
    let waiter = {
        let host = host.clone();
        tokio::spawn(async move { host.wait_idle().await })
    };
    tokio::task::yield_now().await;
    host.cancel();
    host.revoke_preapproval();
    tokio::time::timeout(Duration::from_secs(2), drain(received))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), waiter)
        .await
        .unwrap()
        .unwrap();

    // Run a normal turn so /branch has committed history, arm batch pre-approval, then branch.
    drain(host.prompt("turn two", signal.clone()).unwrap()).await;
    host.wait_idle().await;
    bridge.approved(&["Step one".into(), "Step two".into()], true);
    let ctx = arbitrate_tools::cancel::ExecContext::new(policy.clone());
    arbitrate_tools::registry::Tool::execute(
        bridge.plan.as_ref(),
        &ctx,
        r#"{"action":"start","index":1}"#,
    )
    .await
    .unwrap();
    assert!(policy.pre_approved());

    host.switch("/branch", signal.clone()).await.unwrap();
    assert!(!policy.pre_approved());
    // Starting the next step in the child session must NOT silently re-arm pre-approval.
    arbitrate_tools::registry::Tool::execute(
        bridge.plan.as_ref(),
        &ctx,
        r#"{"action":"start","index":2}"#,
    )
    .await
    .unwrap();
    assert!(
        !policy.pre_approved(),
        "batch pre-approval must not leak across /branch"
    );
    host.shutdown().await;
}

struct BgProvider;

impl Provider for BgProvider {
    fn name(&self) -> &str {
        "fixture-bg"
    }

    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        _cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        Box::pin(async move {
            let has_tool = request.messages.iter().any(|m| m.role == "tool");
            let is_child = request
                .messages
                .iter()
                .any(|m| m.role == "user" && m.content.contains("child bg work"))
                && !request
                    .messages
                    .iter()
                    .any(|m| m.role == "user" && m.content.contains("parent bg trigger"));
            let (send, receive) = mpsc::channel(4);
            if is_child {
                send.try_send(Event::TextDelta("bg child completed".into()))
                    .unwrap();
                send.try_send(Event::TurnDone(TurnDone {
                    finish_reason: "stop".into(),
                    input_tokens: 3,
                    output_tokens: 2,
                    cached_input_tokens: 0,
                }))
                .unwrap();
            } else if !has_tool {
                send.try_send(Event::ToolCallDone(LlmToolCall {
                    id: "bg-call-1".into(),
                    name: "agent".into(),
                    arguments: serde_json::json!({
                        "description": "bg task",
                        "prompt": "child bg work",
                        "run_in_background": true
                    })
                    .to_string(),
                }))
                .unwrap();
                send.try_send(Event::TurnDone(TurnDone {
                    finish_reason: "tool_calls".into(),
                    input_tokens: 3,
                    output_tokens: 2,
                    cached_input_tokens: 0,
                }))
                .unwrap();
            } else {
                send.try_send(Event::TextDelta("parent done".into()))
                    .unwrap();
                send.try_send(Event::TurnDone(TurnDone {
                    finish_reason: "stop".into(),
                    input_tokens: 3,
                    output_tokens: 2,
                    cached_input_tokens: 0,
                }))
                .unwrap();
            }
            Ok(receive)
        })
    }
}

async fn start_bg_runtime(
    fixture: &Fixture,
    provider: &Arc<dyn Provider>,
    storage: Storage,
    sig: &CancelSignal,
) -> SessionRuntime {
    let config = AgentConfig::new(Lane::Provider(provider.clone()), "fixture-initial");
    SessionBuilder::new(
        &fixture.paths,
        &fixture.cwd,
        config,
        Preference::Ask,
        "fixture date",
    )
    .unwrap()
    .start(storage, sig)
    .await
    .unwrap()
}

#[tokio::test]
async fn snapshot_reports_bg_done_badge_for_undelivered_background_notice() {
    let fixture = Fixture::new("session-bg-snapshot", None);
    let (_source, signal) = CancelSource::new();
    let provider: Arc<dyn Provider> = Arc::new(BgProvider);

    let runtime = start_bg_runtime(&fixture, &provider, fixture.new_storage(), &signal).await;
    let id = runtime.id.clone();
    let subagents = runtime.subagents.clone().unwrap();
    let host = SessionHost::new(runtime, fixture.template(), None);
    drain(host.prompt("parent bg trigger", signal.clone()).unwrap()).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if subagents.pending_done_count() == 1 && subagents.active_count() == 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "background subagent did not finish in time"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    host.wait_idle().await;
    let live_start = host.startup();
    assert_eq!(live_start.status.agents, 0);
    assert_eq!(live_start.status.bg_done, 1);
    assert!(host.shutdown().await.is_empty());

    let writer = fixture.store().open_for_resume(&id).unwrap().writer;
    let (_source2, signal2) = CancelSource::new();
    let runtime2 = start_bg_runtime(&fixture, &provider, Storage::Save(writer), &signal2).await;
    assert_eq!(
        runtime2
            .subagents
            .as_ref()
            .unwrap()
            .recover_notices()
            .await
            .unwrap(),
        1
    );
    let host2 = SessionHost::new(
        runtime2,
        Startup {
            resumed: true,
            ..fixture.template()
        },
        None,
    );
    let resumed_start = host2.startup();
    assert_eq!(resumed_start.status.agents, 0);
    assert_eq!(resumed_start.status.bg_done, 1);
    assert!(host2.shutdown().await.is_empty());
}
