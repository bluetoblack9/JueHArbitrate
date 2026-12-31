use arbitrate_state::soul::format_l_candidates_markdown;
use std::{future, sync::Mutex};

use arbitrate_core::types::{ChatResponse, Choice, ToolCall};
use arbitrate_tools::cancel::CancelSource;
use serde_json::json;

use super::*;
use crate::distill::ChatFuture;

fn active_entry(content: String) -> Entry {
    serde_json::from_value(json!({
        "schema_version":1, "name":"active", "tagline":"rationale",
        "content":content, "created_at":1, "updated_at":1
    }))
    .unwrap()
}

#[test]
fn dream_prompt_keeps_order_and_byte_limits_without_private_fields() {
    let mut stale = active_entry("STALE".into());
    stale.name = "stale".into();
    stale.stale_since = Some(1);
    let input = DreamInput {
        projects: vec![
            DreamProject {
                id: "zebra".into(),
                entries: vec![stale, active_entry(format!("{}\n末尾", "x".repeat(398)))],
            },
            DreamProject {
                id: "ant".into(),
                entries: vec![],
            },
        ],
        sessions: vec![DreamSession {
            id: "recent".into(),
            messages: vec![
                Message {
                    role: "system".into(),
                    content: "SYSTEM SECRET".into(),
                    ..Message::default()
                },
                Message {
                    role: "assistant".into(),
                    content: format!("{}后", "中".repeat(100)),
                    reasoning_content: "REASONING SECRET".into(),
                    tool_calls: vec![ToolCall {
                        arguments: "ARGUMENT SECRET".into(),
                        ..ToolCall::default()
                    }],
                    ..Message::default()
                },
            ],
        }],
    };
    let out = build_dream_user_message(&input);
    assert!(out.contains("≥2"));
    assert!(out.contains("-- project zebra (2 entries) --\n* active: rationale"));
    assert!(out.contains(&format!("    {} …\n", "x".repeat(398))));
    assert!(out.contains(&format!("assistant: {}…\n", "中".repeat(100))));
    assert!(out.find("project zebra") < out.find("project ant"));
    assert!(out.find("project ant") < out.find("session recent"));
    assert!(!out.contains("SECRET"));
    assert!(!out.contains("STALE"));
    assert!(!out.contains("末尾"));
    assert!(build_dream_user_message(&DreamInput::default()).contains("(no project memory yet)"));
}

#[test]
fn dream_response_parser_diagnoses_shape_and_projects_dates() {
    let array = parse_l_candidates(" ```json\nHere is the response: [{\"trait\":\"首项\",\"why\":\"来自真实观察\",\"sources\":[\"B\",\"A\",\"B\"],\"first_seen\":\"2026-12-30T12:00:00+08:00\",\"last_seen\":\"0001-01-01T00:00:00Z\"},{\"trait\":\"次项\"}]\n``` ").unwrap();
    assert_eq!(array[0].why, "来自真实观察");
    assert_eq!(array[0].first_seen, Some(1_798_603_200));
    assert_eq!(array[0].last_seen, None);
    assert_eq!(
        format_l_candidates_markdown(&array),
        "- **首项**\n  - 来源 / why: 来自真实观察\n  - sources: A, B\n  - 首次观察：2026-12-30\n\n- **次项**"
    );
    assert_eq!(
        parse_l_candidates("prefix {\"trait\":\"single\"}").unwrap()[0].trait_text,
        "single"
    );
    assert!(
        parse_l_candidates("{\"why\":\"no trait\"}")
            .unwrap()
            .is_empty()
    );
    assert!(parse_l_candidates("[]").unwrap().is_empty());
    assert!(format_l_candidates_markdown(&[]).is_empty());
    assert!(matches!(
        parse_l_candidates(" "),
        Err(DreamError::EmptyResponse)
    ));
    assert!(matches!(
        parse_l_candidates("42"),
        Err(DreamError::ExpectedJson)
    ));
    assert!(matches!(parse_l_candidates("["), Err(DreamError::Array(_))));
    assert!(matches!(
        parse_l_candidates("{\"sources\":45}"),
        Err(DreamError::Object(_))
    ));
    assert!(matches!(
        parse_l_candidates("[{\"last_seen\":\"nonsense\"}]"),
        Err(DreamError::Array(_))
    ));
    assert_eq!(parse_l_candidates("[{}]").unwrap().len(), 1);
}

#[derive(Default)]
struct FakeChat {
    seen: Mutex<Vec<ChatRequest>>,
    choices: Option<Vec<Choice>>,
}

fn choices(content: &[&str]) -> Vec<Choice> {
    content
        .iter()
        .map(|content| Choice {
            message: Message {
                content: (*content).into(),
                ..Message::default()
            },
            ..Choice::default()
        })
        .collect()
}

impl ChatClient for FakeChat {
    fn chat<'client>(&'client self, request: &'client ChatRequest) -> ChatFuture<'client> {
        self.seen.lock().unwrap().push(request.clone());
        Box::pin(async {
            Ok(ChatResponse {
                choices: self
                    .choices
                    .clone()
                    .ok_or_else(|| std::io::Error::other("transport failed"))?,
                ..ChatResponse::default()
            })
        })
    }
}

#[tokio::test]
async fn dream_uses_first_choice_and_counts_normalized_project_and_session_evidence() {
    let client = Arc::new(FakeChat {
        choices: Some(choices(&[
            r#"[
            {"trait":"drop","sources":[" ","ABC"," abc "]},
            {"trait":"keep","why":"中文理由","sources":[" ABC "," abc ","session:one","  "]},
            {"trait":"three","sources":["r1","r2","session:r"]}
        ]"#,
            "ignored invalid answer",
        ])),
        ..FakeChat::default()
    });
    let (_source, cancel) = CancelSource::new();
    let input = DreamInput::default();
    let candidates = Dreamer::new(client.clone())
        .with_model("")
        .with_min_sources(-1)
        .dream(&input, &cancel)
        .await
        .unwrap();
    assert_eq!(
        candidates
            .iter()
            .map(|c| c.trait_text.as_str())
            .collect::<Vec<_>>(),
        ["keep", "three"]
    );
    assert_eq!(candidates[0].sources, ["ABC", "abc", "session:one"]);
    assert_eq!(candidates[0].why, "中文理由");
    let candidates = Dreamer::new(client.clone())
        .with_model("custom")
        .with_min_sources(3)
        .dream(&input, &cancel)
        .await
        .unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].trait_text, "three");
    let seen = client.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].model, "deepseek-flash");
    assert_eq!(seen[0].thinking.as_ref().unwrap().kind, "enabled");
    assert_eq!(
        seen[0]
            .messages
            .iter()
            .map(|m| m.role.as_str())
            .collect::<Vec<_>>(),
        ["system", "user"]
    );
    assert!(!seen[0].stream);
    assert_eq!(seen[1].model, "custom");
    assert!(seen[1].thinking.is_none());
}

#[tokio::test]
async fn dream_distinguishes_transport_no_choices_and_empty_content() {
    let (_source, cancel) = CancelSource::new();
    for (choices, expected) in [
        (None, "transport failed"),
        (Some(vec![]), "no choices"),
        (Some(choices(&["", "[]"])), "empty response"),
    ] {
        let client = Arc::new(FakeChat {
            choices,
            ..Default::default()
        });
        let err = Dreamer::new(client)
            .dream(&DreamInput::default(), &cancel)
            .await
            .unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
    }
}

struct PendingChat {
    started: tokio::sync::Notify,
    released: tokio::sync::Notify,
}

struct SignalOnDrop<'a>(&'a tokio::sync::Notify);

impl Drop for SignalOnDrop<'_> {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl ChatClient for PendingChat {
    fn chat<'client>(&'client self, _: &'client ChatRequest) -> ChatFuture<'client> {
        Box::pin(async {
            let _release = SignalOnDrop(&self.released);
            self.started.notify_one();
            future::pending().await
        })
    }
}

#[tokio::test]
async fn dream_cancellation_and_timeout_release_inflight_futures() {
    let (source, cancel) = CancelSource::new();
    let client = Arc::new(PendingChat {
        started: Default::default(),
        released: Default::default(),
    });
    let dreamer = Dreamer::new(client.clone());
    let input = DreamInput::default();
    let (result, ()) = tokio::join!(dreamer.dream(&input, &cancel), async {
        client.started.notified().await;
        source.cancel();
    });
    assert!(matches!(result, Err(DreamError::Cancelled)));
    tokio::time::timeout(Duration::from_secs(1), client.released.notified())
        .await
        .unwrap();

    let (_source, cancel) = CancelSource::new();
    let result = dreamer
        .with_timeout(Duration::from_millis(10))
        .dream(&DreamInput::default(), &cancel)
        .await;
    assert!(matches!(result, Err(DreamError::Timeout(_))));
    tokio::time::timeout(Duration::from_secs(1), client.released.notified())
        .await
        .unwrap();
}
