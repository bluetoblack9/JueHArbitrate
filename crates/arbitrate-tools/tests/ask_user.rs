use std::sync::Arc;

use arbitrate_tools::{
    askuser::{AskAnswer, AskQuestion, AskUserCallback, Mode, Policy as AskPolicy},
    callbacks::AskUserFuture,
    cancel::ExecContext,
    permission::{Policy, Preference, Workflow},
    registry::{Registry, ToolError},
    tools::ask_user::AskUser,
};
use serde_json::{Value, json};

struct Answer;
impl AskUserCallback for Answer {
    fn ask<'a>(&'a self, questions: &'a [AskQuestion]) -> AskUserFuture<'a> {
        assert_eq!(questions[0].header.as_deref(), Some("Storage"));
        assert_eq!(questions[0].options[0].preview.as_deref(), Some("diagram"));
        Box::pin(async {
            Ok(vec![AskAnswer {
                chosen_ids: vec!["sqlite".into()],
                free_text: String::new(),
                cancelled: false,
            }])
        })
    }
}

fn ctx() -> ExecContext {
    let policy = Arc::new(Policy::new(std::env::current_dir().unwrap(), Preference::Yolo).unwrap());
    policy.set_workflow(Workflow::PlanAnalyze);
    ExecContext::new(policy)
}

#[tokio::test]
async fn preserves_v1_and_v2_result_shapes() {
    let policy = Arc::new(AskPolicy::new(Mode::Ask));
    policy.set_batch_callback(Some(Arc::new(Answer)));
    let mut registry = Registry::new();
    registry.register(Arc::new(AskUser::new(policy))).unwrap();
    let first = json!({"question":"Where?", "header":"Storage",
        "options":[{"id":"sqlite","label":"SQLite","preview":"diagram"},{"id":"files","label":"Files"}]});
    let second = json!({"question":"Which format?",
        "options":[{"id":"json","label":"JSON"},{"id":"txt","label":"Text"}]});
    for (request, expected) in [
        (first.clone(), json!({"chosen_ids":["sqlite"]})),
        (
            json!({"questions":[first, second], "question":"ignored","options":[]}),
            json!({"answers":[{"chosen_ids":["sqlite"]},{"cancelled":true}]}),
        ),
    ] {
        let result = registry
            .dispatch(&ctx(), "ask_user", &request.to_string())
            .await
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&result).unwrap(), expected);
    }
}

#[tokio::test]
async fn validates_without_invoking_callback() {
    let policy = Arc::new(AskPolicy::new(Mode::Ask));
    policy.set_batch_callback(Some(Arc::new(Answer)));
    let mut registry = Registry::new();
    registry.register(Arc::new(AskUser::new(policy))).unwrap();
    for invalid in [
        r#"{"question":"x","options":[{"id":"other","label":"Other"},{"id":"a","label":"A"}]}"#,
        r#"{"question":"x","options":[{"id":"a","label":"A","surprise":true},{"id":"b","label":"B"}]}"#,
        "[]",
    ] {
        assert!(matches!(
            registry.dispatch(&ctx(), "ask_user", invalid).await,
            Err(ToolError::InvalidArgs(_))
        ));
    }
}

#[tokio::test]
async fn disabled_suggests_plain_text() {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(AskUser::new(Arc::new(AskPolicy::new(
            Mode::Disabled,
        )))))
        .unwrap();
    let error = registry
        .dispatch(
            &ctx(),
            "ask_user",
            r#"{"question":"Pick","options":[{"id":"a","label":"A"},{"id":"b","label":"B"}]}"#,
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("plain-text"));
}

struct InvalidChoice(AskAnswer);

impl AskUserCallback for InvalidChoice {
    fn ask<'a>(&'a self, _: &'a [AskQuestion]) -> AskUserFuture<'a> {
        Box::pin(async { Ok(vec![self.0.clone()]) })
    }
}

#[tokio::test]
async fn rejects_malformed_or_unoffered_picker_answers() {
    let policy = Arc::new(AskPolicy::new(Mode::Ask));
    let mut registry = Registry::new();
    registry
        .register(Arc::new(AskUser::new(policy.clone())))
        .unwrap();
    for (ids, free_text, multi_select) in [
        (vec!["a", "a"], "", true),
        (vec!["a", "b"], "", false),
        (vec!["unoffered"], "", false),
        (vec!["a"], "conflicting text", false),
    ] {
        policy.set_batch_callback(Some(Arc::new(InvalidChoice(AskAnswer {
            chosen_ids: ids.into_iter().map(String::from).collect(),
            free_text: free_text.into(),
            cancelled: false,
        }))));
        let inputs = json!({
            "question":"Which?", "options":[{"id":"a","label":"A"},{"id":"b","label":"B"}],
            "multi_select":multi_select,
        });
        assert!(matches!(
            registry
                .dispatch(&ctx(), "ask_user", &inputs.to_string())
                .await,
            Err(ToolError::Execution(_))
        ));
    }
}
