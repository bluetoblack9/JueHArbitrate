use arbitrate_agent::{
    Event,
    agent::SummaryError,
    goal::{TurnResult, Verdict},
};
use arbitrate_core::types::{FilePart, ImagePart, Message, Usage};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use arbitrate_tui::{
    elm::{AppModel, CoreMsg},
    loop_driver::{LoopChannels, TerminalInput, TurnCancelSlot},
    model::{Model, Startup},
    msg::{Effect, GoalToken, Msg},
    ports::{
        AgentHandle, BoxFuture, CommandRequest, CommandResult, GoalPanelProvider, Host,
        PredictionToken, Prepared, TuiOptions,
    },
    render::Block,
    run::{Runtime, drive},
    terminal::InlineTerminal,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, mpsc};

fn command(model: &mut Model, input: &str) -> Vec<Effect> {
    model.update(CoreMsg::Paste(input.into()).into());
    model.update(CoreMsg::Key(KeyEvent::from(KeyCode::Enter)).into())
}

#[test]
fn goal_requires_a_judge_and_reports_an_idle_goal() {
    let mut model = Model::new(Startup {
        interactive: true,
        ..Startup::default()
    });
    assert!(matches!(
        command(&mut model, "/goal").as_slice(),
        [Effect::Commit(Block::Notice(text))] if text.contains("no active goal")
    ));
    assert!(matches!(
        command(&mut model, "/goal finish the migration").as_slice(),
        [Effect::Commit(Block::Error(text))] if text.contains("judge") && text.contains("unavailable")
    ));
    assert!(matches!(
        command(&mut model, "/goal    clear").as_slice(),
        [Effect::Commit(Block::Notice(text))] if text == "no active goal"
    ));
}

fn startup(session_id: &str, condition: &str) -> Startup {
    Startup {
        interactive: true,
        session_id: session_id.into(),
        goal_available: true,
        resume_goal: condition.into(),
        suggestions: true,
        ..Startup::default()
    }
}

fn write(effects: Vec<Effect>, condition: &str) -> GoalToken {
    effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::GoalWrite(token, text) if text == condition => Some(token),
            _ => None,
        })
        .expect("expected a goal metadata write")
}

fn submission(effects: Vec<Effect>, text: &str) -> (GoalToken, String) {
    effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::GoalSubmit(token, directive) if directive.starts_with(text) => {
                Some((token, directive))
            }
            _ => None,
        })
        .expect("expected a goal submission")
}

fn start_stream(model: &mut Model, effects: Vec<Effect>) {
    let (id, text) = effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Prepare(id, input) => Some((id, input.text)),
            _ => None,
        })
        .expect("expected turn preparation");
    model.update(Msg::Prepared(
        id,
        Ok(Prepared {
            text: text.clone(),
            ..Prepared::default()
        }),
    ));
    model.update(Msg::Started(id, Ok(text)));
}

fn start_goal(model: &mut Model, condition: &str) {
    let requested = command(model, &format!("/goal {condition}"));
    let token = write(requested, condition);
    let (token, text) = submission(model.update(Msg::GoalWritten(token, Ok(()))), condition);
    let effects = model.update(Msg::GoalSubmit(token, text));
    start_stream(model, effects);
}

fn finish_stream(model: &mut Model, version: u64, tools: usize) -> Vec<Effect> {
    for event in [
        Event::MessageEnd {
            message: Message {
                role: "assistant".into(),
                content: "fixture evidence".into(),
                ..Message::default()
            },
        },
        Event::TurnEnd {
            index: 0,
            tool_calls: tools,
            usage: Usage::default(),
        },
        Event::AgentEnd {
            turns: 1,
            tool_calls: tools,
            usage: Usage::default(),
        },
    ] {
        model.update(CoreMsg::AgentEvent(event).into());
    }
    let effects = model.update(Msg::Idle(model.streaming_turn().unwrap(), version));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Predict(_)))
    );
    effects
}

fn judge_request(effects: &[Effect]) -> GoalToken {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::GoalJudge(token, _, work) if work.text == "fixture evidence" => {
                Some(token.clone())
            }
            _ => None,
        })
        .expect("expected a judge request with complete work")
}

#[test]
fn goal_commands_and_caps_prioritize_max_turns_over_stalling() {
    let mut model = Model::new(startup("session", ""));
    model.update(Msg::Time(std::time::Duration::from_secs(2), 0));
    start_goal(&mut model, "verify");
    assert_eq!(model.start.status.goal.as_deref(), Some("🎯 goal 0/25"));
    model.update(Msg::Time(std::time::Duration::from_secs(9), 0));
    assert!(matches!(
        command(&mut model, "/goal").as_slice(),
        [Effect::Commit(Block::Notice(text))] if text.contains("verify · turn 0/25 · 7s")
    ));
    for round in 1..=25 {
        let completed = finish_stream(&mut model, round, usize::from(round <= 22));
        let result = model.update(Msg::GoalJudged(
            judge_request(&completed),
            Err("fixture judge fault".into()),
        ));
        if round == 25 {
            assert!(result.iter().any(|effect| matches!(
                effect, Effect::Commit(Block::Notice(text))
                    if text.contains("hit max turns (25). last: judge error: fixture judge fault")
            )));
            assert!(model.start.status.goal.is_none());
            write(result, "");
        } else {
            let (token, text) = submission(result, "The goal is NOT yet met: verify");
            let effects = model.update(Msg::GoalSubmit(token, text));
            start_stream(&mut model, effects);
        }
    }
}

#[test]
fn goal_stalls_only_after_three_consecutive_rounds_without_tools() {
    let mut model = Model::new(startup("session", ""));
    start_goal(&mut model, "verify");
    for (idx, tools) in [0, 0, 1, 0, 0, 0].into_iter().enumerate() {
        let judge = judge_request(&finish_stream(&mut model, idx as u64 + 1, tools));
        let result = model.update(Msg::GoalJudged(
            judge,
            Ok(Verdict {
                reason: "unfinished".into(),
                ..Verdict::default()
            }),
        ));
        if idx < 5 {
            let (token, text) = submission(result, "The goal is NOT yet met: verify");
            let effects = model.update(Msg::GoalSubmit(token, text));
            start_stream(&mut model, effects);
        } else {
            assert!(result.iter().any(|fx| matches!(fx,
                Effect::Commit(Block::Notice(text)) if text.contains("no progress for 3 turns. last: unfinished")
            )));
            assert!(
                result
                    .iter()
                    .all(|fx| !matches!(fx, Effect::GoalSubmit(..)))
            );
            assert!(model.start.status.goal.is_none());
            let clear = write(result, "");
            model.update(Msg::GoalWritten(clear, Ok(())));
        }
    }
}

#[test]
fn goal_stale_verdict_cannot_stop_a_same_name_replacement_or_manual_turn() {
    let mut model = Model::new(startup("session", ""));
    start_goal(&mut model, "verify");
    let old = judge_request(&finish_stream(&mut model, 1, 0));
    start_goal(&mut model, "verify");
    let replaced = judge_request(&finish_stream(&mut model, 2, 0));
    let manual = command(&mut model, "use manual evidence");
    assert!(
        manual
            .iter()
            .any(|effect| matches!(effect, Effect::CancelGoalJudge))
    );
    start_stream(&mut model, manual);
    let latest = judge_request(&finish_stream(&mut model, 3, 1));

    let met = Verdict {
        met: true,
        reason: "verified".into(),
        hint: String::new(),
    };
    for stale in [old, replaced] {
        assert!(
            model
                .update(Msg::GoalJudged(stale, Ok(met.clone())))
                .is_empty()
        );
        assert_eq!(model.start.status.goal.as_deref(), Some("🎯 goal 2/25"));
    }
    write(model.update(Msg::GoalJudged(latest, Ok(met))), "");
}

#[test]
fn resume_goal_once_with_an_empty_history() {
    let mut model = Model::new(startup("session", "verify"));
    let (token, text) = submission(model.update(Msg::Start), "verify");
    assert!(
        model
            .update(Msg::Start)
            .iter()
            .all(|effect| !matches!(effect, Effect::GoalSubmit(..) | Effect::GoalWrite(..)))
    );
    let effects = model.update(Msg::GoalSubmit(token.clone(), text.clone()));
    start_stream(&mut model, effects);
    assert!(model.update(Msg::GoalSubmit(token, text)).is_empty());
}

#[test]
fn manual_input_queued_during_goal_persistence_follows_the_first_work_round() {
    let mut model = Model::new(startup("session", ""));
    let started = write(command(&mut model, "/goal verify"), "verify");
    assert!(command(&mut model, "provide manual evidence").is_empty());
    let (token, text) = submission(model.update(Msg::GoalWritten(started, Ok(()))), "verify");
    let effects = model.update(Msg::GoalSubmit(token, text));
    start_stream(&mut model, effects);

    let queued = finish_stream(&mut model, 1, 0);
    assert!(
        queued
            .iter()
            .all(|effect| !matches!(effect, Effect::GoalJudge(..)))
    );
    assert!(queued.iter().any(|effect| matches!(
        effect, Effect::Prepare(_, input) if input.text == "provide manual evidence"
    )));
    start_stream(&mut model, queued);
    judge_request(&finish_stream(&mut model, 2, 0));
}

#[test]
fn manual_input_waiting_for_clear_runs_in_parent_before_deferred_switch() {
    for name in ["/compact", "/branch", "/clear"] {
        for published in [true, false] {
            let mut model = Model::new(startup("parent", "verify"));
            let clear = write(command(&mut model, "/goal clear"), "");
            assert!(command(&mut model, "manual follow-up").is_empty());
            assert!(command(&mut model, name).is_empty());

            let ready = model.update(Msg::GoalWritten(clear, Ok(())));
            assert!(ready.iter().any(|effect| matches!(
                effect, Effect::Prepare(_, input) if input.text == "manual follow-up"
            )));
            assert!(!ready.iter().any(|fx| matches!(fx, Effect::Command(..))));
            start_stream(&mut model, ready);
            let done = finish_stream(&mut model, 1, 0);
            let switch = done
                .iter()
                .find_map(|fx| match fx {
                    Effect::Command(id, CommandRequest::Session(command)) if *command == name => {
                        Some(*id)
                    }
                    _ => None,
                })
                .unwrap();
            let result = if published {
                Ok(CommandResult::Switch(
                    Box::new(startup("child", "")),
                    vec![],
                ))
            } else {
                Err("switch failed".into())
            };
            let completed = model.update(Msg::CommandDone(switch, result));
            assert!(!completed.iter().any(|fx| matches!(fx, Effect::Prepare(..))));
            assert_eq!(
                model.start.session_id,
                if published { "child" } else { "parent" }
            );
        }
    }
}

#[test]
fn goal_cancel_during_start_waits_for_write_and_allows_clear_retry() {
    let mut model = Model::new(startup("session", ""));
    let started = write(command(&mut model, "/goal verify"), "verify");
    let canceled = model.update(CoreMsg::Key(KeyEvent::from(KeyCode::Esc)).into());
    assert!(
        !canceled
            .iter()
            .any(|effect| matches!(effect, Effect::GoalWrite(..)))
    );
    let acknowledged = model.update(Msg::GoalWritten(started, Ok(())));
    assert!(
        !acknowledged
            .iter()
            .any(|effect| matches!(effect, Effect::GoalSubmit(..)))
    );
    let clear = write(acknowledged, "");
    assert!(matches!(
        model.update(Msg::GoalWritten(clear, Err("write failed".into()))).as_slice(),
        [Effect::Commit(Block::Error(message))] if message.contains("saved goal may still be present")
    ));
    let retry = write(command(&mut model, "/goal clear"), "");
    assert!(matches!(
        model.update(Msg::GoalWritten(retry, Ok(()))).as_slice(),
        [Effect::Commit(Block::Notice(message))] if message.contains("goal cleared")
    ));
}

#[test]
fn review_clear_waiting_for_start_cannot_be_replaced() {
    let mut model = Model::new(startup("parent", ""));
    let start = write(command(&mut model, "/goal first"), "first");
    command(&mut model, "/goal clear");
    let retry = command(&mut model, "/goal replacement");
    let clearing = write(model.update(Msg::GoalWritten(start, Ok(()))), "");
    assert!(matches!(
        retry.as_slice(),
        [Effect::Commit(Block::Error(_))]
    ));
    model.update(Msg::GoalWritten(clearing, Ok(())));
    let replacement = write(command(&mut model, "/goal replacement"), "replacement");
    model.update(Msg::GoalWritten(replacement, Err("disk full".into())));
    assert!(matches!(command(&mut model, "/goal clear").as_slice(),
        [Effect::Commit(Block::Notice(text))] if text == "no active goal"));
}

#[test]
fn review_escape_during_switch_clears_only_if_parent_stays_active() {
    for name in ["/branch", "/clear"] {
        for published in [true, false] {
            let mut model = Model::new(startup("parent", ""));
            start_goal(&mut model, "verify");
            let judge = judge_request(&finish_stream(&mut model, 1, 1));
            let switch = command(&mut model, name)
                .into_iter()
                .find_map(|fx| match fx {
                    Effect::Command(id, CommandRequest::Session(_)) => Some(id),
                    _ => None,
                })
                .unwrap();
            let cancel = model.update(CoreMsg::Key(KeyEvent::from(KeyCode::Esc)).into());
            assert!(
                cancel
                    .iter()
                    .any(|fx| matches!(fx, Effect::CancelCommand(id) if *id == switch))
            );
            assert!(!cancel.iter().any(|fx| matches!(fx, Effect::Commit(Block::Notice(text)) if text.contains("goal canceled"))));
            let result = if published {
                Ok(CommandResult::Switch(
                    Box::new(startup("child", "")),
                    vec![],
                ))
            } else {
                Err("cancelled".into())
            };
            let done = model.update(Msg::CommandDone(switch, result));
            if published {
                assert!(done.iter().all(|fx| !matches!(fx, Effect::GoalWrite(..))));
                assert!(done.iter().any(|fx| matches!(fx, Effect::Commit(Block::Notice(text)) if text.contains("parent") && text.contains("/goal clear"))));
            } else {
                assert_eq!(write(done, "").session_id, "parent");
            }
            assert!(
                model
                    .update(Msg::GoalJudged(judge, Ok(Verdict::default())))
                    .is_empty()
            );
        }
    }
}

#[test]
fn goal_compaction_rejudges_the_original_work_once_or_restores_the_stored_verdict() {
    for destination in [Some("child"), Some("session"), None] {
        let mut model = Model::new(startup("session", ""));
        let started = write(command(&mut model, "/goal verify"), "verify");
        assert!(command(&mut model, "/compact").is_empty());
        let (token, text) = submission(model.update(Msg::GoalWritten(started, Ok(()))), "verify");
        let effects = model.update(Msg::GoalSubmit(token, text));
        start_stream(&mut model, effects);
        let work = finish_stream(&mut model, 1, 2);
        let old = judge_request(&work);
        let switch = work
            .iter()
            .find_map(|effect| match effect {
                Effect::Command(id, CommandRequest::Session("/compact")) => Some(*id),
                _ => None,
            })
            .expect("compact waits until the start write and first work round are acknowledged");
        let pending = Verdict {
            met: false,
            reason: "pre-compact verdict".into(),
            hint: String::new(),
        };
        assert!(
            model
                .update(Msg::GoalJudged(old.clone(), Ok(pending)))
                .is_empty()
        );

        if let Some(session_id) = destination {
            let mut next = startup(session_id, "verify");
            next.turn_version = 2;
            let completed = model.update(Msg::CommandDone(
                switch,
                Ok(CommandResult::Switch(Box::new(next), vec![])),
            ));
            let new = judge_request(&completed);
            assert_ne!(new.generation, old.generation);
            assert_eq!(new.session_id, session_id);
            assert_eq!(new.turn_version, 2);
            assert!(
                model
                    .update(Msg::GoalJudged(old, Ok(Verdict::default())))
                    .is_empty()
            );
            assert_eq!(model.start.status.goal.as_deref(), Some("🎯 goal 1/25"));
            assert!(
                completed
                    .iter()
                    .all(|effect| !matches!(effect, Effect::GoalSubmit(..)))
            );
        } else {
            let completed = model.update(Msg::CommandDone(switch, Err("compact failed".into())));
            assert!(
                completed
                    .iter()
                    .all(|effect| !matches!(effect, Effect::GoalJudge(..)))
            );
            let (_, text) = submission(completed, "The goal is NOT yet met: verify");
            assert!(text.contains("pre-compact verdict"));
        }
    }
}

struct GoalHost {
    work: mpsc::UnboundedSender<(String, mpsc::Sender<Event>, CancelSignal)>,
    goal: Mutex<String>,
    judging: Notify,
    judge_canceled: Notify,
    cleared: Notify,
}

impl Host for GoalHost {
    fn turn_version(&self) -> u64 {
        1
    }
}

impl AgentHandle for GoalHost {
    fn prompt(&self, text: &str, cancel: CancelSignal) -> Result<mpsc::Receiver<Event>, String> {
        let (events, response) = mpsc::channel(4);
        self.work.send((text.into(), events, cancel)).unwrap();
        Ok(response)
    }

    fn prompt_files(
        &self,
        text: &str,
        _: Vec<ImagePart>,
        _: Vec<FilePart>,
        cancel: CancelSignal,
    ) -> Result<mpsc::Receiver<Event>, String> {
        self.prompt(text, cancel)
    }

    fn messages(&self) -> Vec<Message> {
        vec![]
    }

    fn reset(&self, _: Vec<Message>) -> Result<(), String> {
        unreachable!()
    }

    fn summarise(&self, _: CancelSignal) -> BoxFuture<'_, Result<(String, Usage), SummaryError>> {
        unreachable!()
    }

    fn set_model(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }

    fn set_effort(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }

    fn set_mode_label(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }

    fn attach_predicted_next(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }

    fn record_prediction(
        &self,
        _: PredictionToken,
        _: String,
        _: CancelSignal,
    ) -> BoxFuture<'_, Result<bool, String>> {
        unreachable!()
    }

    fn cancel(&self) {}

    fn wait_idle(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

impl GoalPanelProvider for GoalHost {
    fn set_active(&self, _: bool) {}

    fn set_goal(&self, session_id: String, condition: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            assert_eq!(session_id, "session");
            let mut goal = self.goal.lock().unwrap();
            *goal = condition;
            if goal.is_empty() {
                self.cleared.notify_one();
            }
            Ok(())
        })
    }

    fn judge(
        &self,
        _: String,
        work: TurnResult,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<Verdict, String>> {
        Box::pin(async move {
            assert_eq!(work.text, "fixture reply");
            self.judging.notify_one();
            cancel.cancelled().await;
            self.judge_canceled.notify_one();
            Err("canceled".into())
        })
    }
}

async fn cancel_runtime_goal(wait_for_judge: bool) {
    let (work, mut requests) = mpsc::unbounded_channel();
    let host = Arc::new(GoalHost {
        work,
        goal: Mutex::default(),
        judging: Notify::new(),
        judge_canceled: Notify::new(),
        cleared: Notify::new(),
    });
    let (input, inputs) = mpsc::channel(1);
    let (_source, signal) = CancelSource::new();
    let mut options = TuiOptions::new(host.clone());
    options.m4_slots.goal = Some(host.clone());
    let mut channels = LoopChannels::minimal(signal.clone());
    channels.terminal_rx = Some(inputs);
    let runtime = Runtime::new(options, host.clone(), TurnCancelSlot::new(signal));
    let mut terminal = InlineTerminal::from_backend(TestBackend::new(82, 24), 1).unwrap();
    let mut model = Model::new(startup("session", ""));
    let mut output = vec![];
    let interaction = async {
        input
            .send(TerminalInput::Paste("/goal verify".into()))
            .await
            .unwrap();
        input
            .send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
            .await
            .unwrap();
        let (text, events, cancel) = requests.recv().await.unwrap();
        assert_eq!(text, "verify");
        assert_eq!(*host.goal.lock().unwrap(), "verify");
        if wait_for_judge {
            events
                .send(Event::MessageEnd {
                    message: Message {
                        role: "assistant".into(),
                        content: "fixture reply".into(),
                        ..Message::default()
                    },
                })
                .await
                .unwrap();
            events
                .send(Event::AgentEnd {
                    turns: 1,
                    tool_calls: 0,
                    usage: Usage::default(),
                })
                .await
                .unwrap();
            drop(events);
            host.judging.notified().await;
            input
                .send(TerminalInput::Key(KeyEvent::from(KeyCode::Esc)))
                .await
                .unwrap();
            host.judge_canceled.notified().await;
            host.cleared.notified().await;
            drop(input);
        } else {
            input
                .send(TerminalInput::Key(KeyEvent::from(KeyCode::Esc)))
                .await
                .unwrap();
            cancel.cancelled().await;
            input
                .send(TerminalInput::Key(KeyEvent::new(
                    KeyCode::Char('c'),
                    KeyModifiers::CONTROL,
                )))
                .await
                .unwrap();
            input.closed().await;
            drop(events);
            host.cleared.notified().await;
        }
        assert!(requests.try_recv().is_err());
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            drive(&mut terminal, &mut model, runtime, channels, &mut output),
            interaction
        )
    })
    .await
    .expect("goal cancellation must drain and finish");
    result.unwrap();
    assert!(host.goal.lock().unwrap().is_empty());
}

#[tokio::test]
async fn goal_cancel_during_judge_cancels_the_request_and_clears() {
    cancel_runtime_goal(true).await;
}

#[tokio::test]
async fn goal_cancel_before_exit_drains_the_work_before_clearing() {
    cancel_runtime_goal(false).await;
}

#[test]
fn session_notification_belongs_to_the_completed_turn_before_goal_continues() {
    let mut model = Model::new(startup("session-a", ""));
    model.set_session_notify_seconds(Some(60));
    start_goal(&mut model, "finish the migration");

    model.update(Msg::Time(Duration::from_secs(60), 0));
    let effects = finish_stream(&mut model, 1, 1);
    let notifications = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::NotifySession(sid, notice) if sid == "session-a" => Some(notice),
            _ => None,
        })
        .collect::<Vec<_>>();
    let [notice] = notifications.as_slice() else {
        panic!("expected one notification before the judge: {effects:?}");
    };
    assert_eq!(notice.event, "session.completed");
    assert_eq!(notice.title, "arbitrate: task finished in 1m0s");
    assert_eq!(notice.body, "Task: finish the migration");
    let notify = effects
        .iter()
        .position(|effect| matches!(effect, Effect::NotifySession(..)));
    let judge = effects
        .iter()
        .position(|effect| matches!(effect, Effect::GoalJudge(..)));
    assert!(
        notify
            .zip(judge)
            .is_some_and(|(notify, judge)| notify < judge)
    );
}

#[test]
fn notification_threshold_applies_to_cancelled_and_failed_streams() {
    for (threshold, millis, cancelled, failed, expected) in [
        (Some(60), 59_000, false, false, false),
        (Some(60), 59_999, false, false, false),
        (Some(60), 60_000, false, false, true),
        (Some(12), 12_000, false, true, true),
        (Some(12), 12_000, true, false, false),
        (Some(0), 60_000, false, false, false),
        (Some(-1), 60_000, false, false, false),
        (None, 60_000, false, false, false),
    ] {
        let mut model = Model::new(startup("session-a", ""));
        model.set_session_notify_seconds(threshold);
        let prompt = format!("   {}   \nsecond line", "界".repeat(170));
        let effects = command(&mut model, &prompt);
        start_stream(&mut model, effects);
        let turn = model.streaming_turn().unwrap();
        if cancelled {
            model.update(CoreMsg::Key(KeyEvent::from(KeyCode::Esc)).into());
        }
        if failed {
            model.update(
                CoreMsg::AgentEvent(Event::ErrorEvent {
                    err: "fixture failure".into(),
                })
                .into(),
            );
        }
        model.update(Msg::Time(Duration::from_millis(millis), 0));
        let notifications = model
            .update(Msg::Idle(turn.clone(), 1))
            .into_iter()
            .filter_map(|effect| match effect {
                Effect::NotifySession(sid, notice) => Some((sid, notice)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(notifications.len(), usize::from(expected));
        if let Some((sid, notice)) = notifications.first() {
            assert_eq!(sid, "session-a");
            assert_eq!(notice.body, format!("Task: {}…", "界".repeat(159)));
        }
        assert!(model.update(Msg::Idle(turn, 1)).is_empty());
    }
}

#[test]
fn old_idle_cannot_finish_a_queued_turn_or_a_turn_in_a_new_session() {
    let mut model = Model::new(startup("session-a", ""));
    model.set_session_notify_seconds(Some(1));
    let effects = command(&mut model, "first task");
    start_stream(&mut model, effects);
    let first = model.streaming_turn().unwrap();
    command(&mut model, "queued task");
    model.update(Msg::Time(Duration::from_secs(1), 0));
    let effects = model.update(Msg::Idle(first.clone(), 1));
    assert!(effects.iter().any(
        |e| matches!(e, Effect::NotifySession(_, notice) if notice.body == "Task: first task")
    ));
    start_stream(&mut model, effects);
    assert!(model.update(Msg::Idle(first.clone(), 1)).is_empty());
    assert!(model.busy());
    model.update(Msg::Switch(Box::new(startup("session-b", ""))));
    let queued = model.streaming_turn().unwrap();
    model.update(Msg::Idle(queued, 2));
    let effects = command(&mut model, "new task");
    start_stream(&mut model, effects);
    assert!(model.update(Msg::Idle(first, 1)).is_empty());
    assert!(model.busy());
}

struct SlowSessionNotifier {
    started: Notify,
    cancelled: Notify,
}

impl arbitrate_tui::ports::SessionNotifier for SlowSessionNotifier {
    fn notify_turn_complete(
        &self,
        session_id: String,
        notification: arbitrate_agent::Notification,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            assert_eq!(session_id, "session");
            assert_eq!(notification.body, "Task: before webhook");
            self.started.notify_one();
            cancel.cancelled().await;
            self.cancelled.notify_one();
            Ok(())
        })
    }
}

#[tokio::test]
async fn slow_session_notification_does_not_block_the_next_turn_or_shutdown() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let (work, mut requests) = mpsc::unbounded_channel();
    let host = Arc::new(GoalHost {
        work,
        goal: Mutex::default(),
        judging: Notify::new(),
        judge_canceled: Notify::new(),
        cleared: Notify::new(),
    });
    let notifier = Arc::new(SlowSessionNotifier {
        started: Notify::new(),
        cancelled: Notify::new(),
    });
    let (input, inputs) = mpsc::channel(1);
    let (_source, signal) = CancelSource::new();
    let mut options = TuiOptions::new(host.clone());
    options.m4_slots.notifier = Some(notifier.clone());
    let mut channels = LoopChannels::minimal(signal.clone());
    channels.terminal_rx = Some(inputs);
    let now = Arc::new(AtomicU64::new(0));
    let mut runtime = Runtime::new(options, host, TurnCancelSlot::new(signal));
    runtime.clock = Box::new({
        let now = now.clone();
        move || (Duration::from_secs(now.load(Ordering::Relaxed)), 0)
    });
    let mut terminal = InlineTerminal::from_backend(TestBackend::new(82, 24), 1).unwrap();
    let mut model = Model::new(startup("session", ""));
    let mut output = vec![];
    let interaction = async {
        input
            .send(TerminalInput::Paste("before webhook".into()))
            .await
            .unwrap();
        input
            .send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
            .await
            .unwrap();
        let (_, events, _) = requests.recv().await.unwrap();
        now.store(60, Ordering::Relaxed);
        drop(events);
        notifier.started.notified().await;
        input
            .send(TerminalInput::Paste("during webhook".into()))
            .await
            .unwrap();
        input
            .send(TerminalInput::Key(KeyEvent::from(KeyCode::Enter)))
            .await
            .unwrap();
        let (text, events, _) = requests.recv().await.unwrap();
        assert_eq!(text, "during webhook");
        drop(events);
        drop(input);
        notifier.cancelled.notified().await;
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            drive(&mut terminal, &mut model, runtime, channels, &mut output),
            interaction
        )
    })
    .await
    .expect("notification should not block the terminal");
    result.unwrap();
}
