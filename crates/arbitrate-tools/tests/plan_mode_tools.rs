use std::sync::{Arc, Mutex};

use arbitrate_tools::{
    askuser::{AskAnswer, AskQuestion, AskUserCallback, Mode, Policy as AskPolicy},
    callbacks::AskUserFuture,
    cancel::{CancelSource, ExecContext},
    permission::{Policy, Preference, Workflow},
    registry::{Registry, ToolError},
    tools::{
        plan::{Action, Plan, Status},
        propose::{Options, Propose, Sink},
    },
};

fn policy() -> Arc<Policy> {
    Arc::new(Policy::new(std::env::current_dir().unwrap(), Preference::Yolo).unwrap())
}

struct Picker {
    answer: Vec<AskAnswer>,
    cancel: Option<Arc<CancelSource>>,
}
impl AskUserCallback for Picker {
    fn ask<'a>(&'a self, questions: &'a [AskQuestion]) -> AskUserFuture<'a> {
        assert_eq!(questions[0].options.len(), 4);
        Box::pin(async {
            if let Some(cancel) = &self.cancel {
                cancel.cancel();
            }
            Ok(self.answer.clone())
        })
    }
}

struct Decisions {
    log: Mutex<Vec<String>>,
    cancel: Option<Arc<CancelSource>>,
}
impl Sink for Decisions {
    fn approved(&self, steps: &[String], batch: bool) {
        self.log
            .lock()
            .unwrap()
            .push(format!("approved {steps:?} {batch}"));
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }
    fn adjust_requested(&self, feedback: &str) {
        self.log.lock().unwrap().push(format!("adjust {feedback}"));
    }
    fn cancelled(&self) {
        self.log.lock().unwrap().push("cancelled".into());
    }
}

fn choice(id: &str) -> AskAnswer {
    AskAnswer {
        chosen_ids: vec![id.into()],
        free_text: String::new(),
        cancelled: false,
    }
}

#[tokio::test]
async fn proposal_distinguishes_picker_decision_from_turn_cancellation() {
    let input = r#"{"problem":"Change storage","steps":["Add SQLite"]}"#;
    for (answer, cancel_before, cancel_after, expected) in [
        (
            vec![choice("approve_batch")],
            false,
            true,
            Some(("approved", "approved [\"Add SQLite\"] true")),
        ),
        (
            vec![choice("approve")],
            false,
            false,
            Some(("approved", "approved [\"Add SQLite\"] false")),
        ),
        (
            vec![choice("adjust")],
            false,
            false,
            Some(("adjust requested", "adjust ")),
        ),
        (
            vec![choice("cancel")],
            false,
            false,
            Some(("cancelled", "cancelled")),
        ),
        (
            vec![AskAnswer {
                chosen_ids: vec![],
                free_text: String::new(),
                cancelled: true,
            }],
            false,
            false,
            Some(("cancelled", "cancelled")),
        ),
        (vec![], false, false, None),
        (vec![choice("typo")], false, false, None),
        (vec![choice("approve")], true, false, None),
    ] {
        let (source, signal) = CancelSource::new();
        let source = Arc::new(source);
        let picker = Arc::new(AskPolicy::new(Mode::Ask));
        picker.set_batch_callback(Some(Arc::new(Picker {
            answer,
            cancel: cancel_before.then(|| source.clone()),
        })));
        let decisions = Arc::new(Decisions {
            log: Mutex::new(vec![]),
            cancel: cancel_after.then(|| source.clone()),
        });
        let mut registry = Registry::new();
        registry
            .register(Arc::new(Propose::new(
                picker,
                decisions.clone(),
                Options::default(),
            )))
            .unwrap();
        let permission = policy();
        permission.set_workflow(Workflow::PlanAnalyze);
        let result = registry
            .dispatch(
                &ExecContext::with_cancel(permission, signal),
                "propose",
                input,
            )
            .await;
        match expected {
            Some((marker, decision)) => {
                assert!(result.unwrap().starts_with(&format!("[plan: {marker}]")));
                assert_eq!(*decisions.log.lock().unwrap(), [decision]);
            }
            None => {
                assert!(decisions.log.lock().unwrap().is_empty());
                assert_eq!(result.unwrap_err().is_cancelled(), cancel_before);
            }
        }
    }
}

struct StepSink(Arc<CancelSource>);

#[tokio::test]
async fn same_steps_reopen_approval_after_adjustment() {
    struct LastApproval;
    impl arbitrate_tools::tools::propose::DuplicateChecker for LastApproval {
        fn active_approved_steps(&self) -> Option<Vec<String>> {
            Some(vec!["Add SQLite ".into()])
        }
    }
    let ask = Arc::new(AskPolicy::new(Mode::Ask));
    ask.set_batch_callback(Some(Arc::new(Picker {
        answer: vec![choice("approve")],
        cancel: None,
    })));
    let decisions = Arc::new(Decisions {
        log: Mutex::new(Vec::new()),
        cancel: None,
    });
    let permission = policy();
    permission.set_workflow(Workflow::PlanExecute);
    let ctx = ExecContext::new(permission.clone());
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Propose::new(
            ask,
            decisions.clone(),
            Options {
                duplicate_checker: Some(Arc::new(LastApproval)),
                ..Options::default()
            },
        )))
        .unwrap();
    let input = r#"{"problem":"Change storage","steps":["Add SQLite"]}"#;
    let duplicate = registry.dispatch(&ctx, "propose", input).await.unwrap();
    assert!(duplicate.starts_with("[plan: duplicate]"));
    assert!(decisions.log.lock().unwrap().is_empty());
    permission.set_workflow(Workflow::PlanAnalyze);
    let again = registry.dispatch(&ctx, "propose", input).await.unwrap();
    assert!(again.starts_with("[plan: approved]"));
    assert_eq!(
        *decisions.log.lock().unwrap(),
        ["approved [\"Add SQLite\"] false"]
    );
}

impl arbitrate_tools::tools::plan::Sink for StepSink {
    fn step_changed(
        &self,
        action: Option<(Action, usize)>,
        _: Vec<arbitrate_tools::tools::plan::Step>,
        _: Option<usize>,
    ) {
        if action.is_some() {
            self.0.cancel();
        }
    }
}

#[tokio::test]
async fn step_transitions_emit_defensive_snapshots() {
    let (source, signal) = CancelSource::new();
    let plan = Arc::new(Plan::new(Some(Arc::new(StepSink(Arc::new(source))))));
    plan.seed(&["first".into(), "second".into()]);
    let mut registry = Registry::new();
    registry.register(plan.clone()).unwrap();
    let p = policy();
    let execute = ExecContext::with_cancel(p.clone(), signal);
    let start = registry
        .dispatch(&execute, "plan", r#"{"action":"start","index":1}"#)
        .await
        .unwrap();
    assert!(start.starts_with("[plan: step 1 started]"));
    assert!(matches!(
        registry
            .dispatch(&execute, "plan", r#"{"action":"start","index":2}"#)
            .await,
        Err(ToolError::Cancelled(_))
    ));
    let before = plan.snapshot();
    registry
        .dispatch(
            &ExecContext::new(p.clone()),
            "plan",
            r#"{"action":"start","index":2}"#,
        )
        .await
        .unwrap();
    assert_eq!(plan.snapshot().0[0].status, Status::Pending);
    assert_eq!(plan.snapshot().1, Some(1));
    assert_eq!(before.0[0].status, Status::InProgress);
    p.set_workflow(Workflow::PlanAnalyze);
    assert!(
        registry
            .dispatch(
                &ExecContext::new(p),
                "plan",
                r#"{"action":"skip","index":2}"#
            )
            .await
            .unwrap_err()
            .is_denied()
    );
    assert_eq!(plan.snapshot().1, Some(1));
}

struct Observers(Mutex<Vec<&'static str>>);

impl arbitrate_tools::tools::propose::DuplicateChecker for Observers {
    fn active_approved_steps(&self) -> Option<Vec<String>> {
        self.0.lock().unwrap().push("duplicate");
        Some(vec![" Add SQLite ".into()])
    }
}

impl arbitrate_tools::tools::propose::ContextReceiver for Observers {
    fn on_propose_start(&self, problem: &str, steps: &[String], why_now: &str) {
        self.0.lock().unwrap().push("context");
        assert_eq!(problem, "Change storage");
        assert_eq!(steps, ["Add SQLite"]);
        assert_eq!(why_now, "Deploy this week");
    }
}

impl arbitrate_tools::tools::propose::ArtifactReporter for Observers {
    fn last_artifact_status(&self) -> Result<Option<std::path::PathBuf>, String> {
        self.0.lock().unwrap().push("artifact");
        Err("test disk failure".into())
    }
}

impl AskUserCallback for Observers {
    fn ask<'a>(&'a self, _: &'a [AskQuestion]) -> AskUserFuture<'a> {
        self.0.lock().unwrap().push("picker");
        Box::pin(async { Ok(vec![choice("approve")]) })
    }
}

impl Sink for Observers {
    fn approved(&self, _: &[String], _: bool) {
        self.0.lock().unwrap().push("approved");
    }
    fn adjust_requested(&self, _: &str) {
        panic!("expected an approval");
    }
    fn cancelled(&self) {
        panic!("expected an approval");
    }
}

#[tokio::test]
async fn approved_artifact_status_is_observational() {
    let observer = Arc::new(Observers(Mutex::new(vec![])));
    let picker = Arc::new(AskPolicy::new(Mode::Ask));
    picker.set_batch_callback(Some(observer.clone()));
    let options = Options {
        duplicate_checker: Some(observer.clone()),
        context_receiver: Some(observer.clone()),
        artifact_reporter: Some(observer.clone()),
        ..Options::default()
    };
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Propose::new(
            picker.clone(),
            observer.clone(),
            options,
        )))
        .unwrap();
    let permission = policy();
    let ctx = ExecContext::new(permission.clone());
    let input =
        r#"{"problem":"Change storage","steps":["Add SQLite"],"why_now":"Deploy this week"}"#;

    permission.set_workflow(Workflow::PlanExecute);
    picker.set_mode(Mode::Disabled);
    assert!(registry.dispatch(&ctx, "propose", input).await.is_err());
    assert!(observer.0.lock().unwrap().is_empty());
    assert_eq!(permission.workflow(), Workflow::PlanExecute);

    picker.set_mode(Mode::Ask);
    assert!(
        registry
            .dispatch(&ctx, "propose", input)
            .await
            .unwrap()
            .starts_with("[plan: duplicate]")
    );
    assert_eq!(*observer.0.lock().unwrap(), ["duplicate"]);

    permission.set_workflow(Workflow::PlanAnalyze);
    observer.0.lock().unwrap().clear();
    let result = registry.dispatch(&ctx, "propose", input).await.unwrap();
    assert!(result.starts_with("[plan: approved]"));
    assert!(result.contains("test disk failure"));
    assert_eq!(
        *observer.0.lock().unwrap(),
        ["context", "picker", "approved", "artifact"]
    );
}
