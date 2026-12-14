mod memory_support;
#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::io;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arbitrate_agent::distill::{
    Candidate, ChatClient, ChatFuture, DistillError, Distiller, FilterDecision, parse_candidates,
    save_candidate,
};
use arbitrate_agent::hooks::{PrePromptHook, PrePromptIn};
use arbitrate_agent::memory_hook::{MemoryHook, MemoryHookOptions};
use arbitrate_core::types::{ChatResponse, Choice, Message, ToolCall};
use arbitrate_deepseek::{Client, wire::ChatRequest};
use arbitrate_state::memory::Entry;
use arbitrate_tools::cancel::CancelSource;
use memory_support::Fixture;
use mock_http::{MockHttp, Reply};
use serde_json::{Value, json};

const SAMPLE: &str = r#"{"name":"storage-format","tagline":"Keep a line per decision","content":"One stable record per durable decision.","tags":["architecture"]}"#;

fn message(role: &str, content: impl Into<String>) -> Message {
    Message {
        role: role.into(),
        content: content.into(),
        ..Message::default()
    }
}

struct RecordingChat {
    response: &'static str,
    requests: Mutex<Vec<ChatRequest>>,
}

impl ChatClient for RecordingChat {
    fn chat<'a>(&'a self, request: &'a ChatRequest) -> ChatFuture<'a> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(request.clone());
            Ok(ChatResponse {
                choices: vec![Choice {
                    message: message("assistant", self.response),
                    ..Choice::default()
                }],
                ..ChatResponse::default()
            })
        })
    }
}

#[tokio::test]
async fn distill_request_renders_transcript_and_honors_cap() {
    let chat = Arc::new(RecordingChat {
        response: r#"[{"name":"one","tagline":"t","content":"c"},{"name":"two","tagline":"t","content":"c"},{"name":"three","tagline":"t","content":"c"}]"#,
        requests: Mutex::new(Vec::new()),
    });
    let distiller = Distiller::new(chat.clone()).with_max_candidates(NonZeroUsize::new(2).unwrap());
    let (_source, cancel) = CancelSource::new();
    let arguments = "参".repeat(201);
    let tool_result = "答".repeat(801);
    let history = [
        message("system", "private instructions"),
        message("user", "Record a project decision"),
        Message {
            reasoning_content: "private reasoning".into(),
            predicted_next: "local prediction".into(),
            tool_calls: vec![ToolCall {
                name: "inspect".into(),
                arguments,
                ..ToolCall::default()
            }],
            ..message("assistant", "checked")
        },
        Message {
            tool_call_id: "inspect-1".into(),
            ..message("tool", tool_result)
        },
    ];
    let candidates = distiller.distill(&history, &cancel).await.unwrap();
    assert_eq!(
        candidates
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["one", "two"]
    );
    let requests = chat.requests.lock().unwrap();
    let [request] = requests.as_slice() else {
        panic!("expected one logical request")
    };
    assert!(!request.stream);
    assert_eq!(request.model, "deepseek-flash");
    assert_eq!(request.thinking.as_ref().unwrap().kind, "enabled");
    let [system, user] = request.messages.as_slice() else {
        panic!("expected framing and transcript")
    };
    assert_eq!((&*system.role, &*user.role), ("system", "user"));
    assert!(system.content.contains("arbitrate"));
    assert!(system.content.contains("[]"));
    assert!(system.content.contains("500 words"));
    assert!(user.content.contains("up to 2 candidates"));
    assert!(user.content.contains("user: Record a project decision"));
    assert!(user.content.contains("assistant: checked"));
    assert!(
        user.content
            .contains(&format!("[tool call: inspect({}…)]", "参".repeat(200)))
    );
    assert!(
        user.content
            .contains(&format!("[tool result inspect-1]: {}…", "答".repeat(800)))
    );
    for private in [
        "private instructions",
        "private reasoning",
        "local prediction",
    ] {
        assert!(!user.content.contains(private));
    }
}

#[test]
fn candidate_fence_takes_precedence_over_brackets_in_prose() {
    for preamble in ["[1] 建议如下", "Here is the {decision}"] {
        for json in [SAMPLE.to_string(), format!("[{SAMPLE}]")] {
            let reply = format!("{preamble}\n```json\n{json}\n```\nEnd");
            let candidates = parse_candidates(&reply).unwrap();
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].name, "storage-format");
        }
    }
    assert!(parse_candidates("[1]\n```json\n[{broken]\n```").is_err());
    let literal = SAMPLE.replace(
        "One stable record per durable decision.",
        "Use ```json and ```.",
    );
    assert_eq!(
        parse_candidates(&literal).unwrap()[0].content,
        "Use ```json and ```."
    );
    assert!(matches!(
        parse_candidates(&literal.replace("storage-format", "Bad-Name")),
        Err(DistillError::InvalidCandidate(_))
    ));
}

#[test]
fn parse_distill_candidates_accepts_known_formats_and_rejects_garbage() {
    let variants = [
        SAMPLE.to_owned(),
        format!("[{SAMPLE}]"),
        format!("```text\n[{SAMPLE}]\n```"),
        format!("Here is the decision:\n[{SAMPLE}]"),
        format!("One decision follows:\n```json\n[{SAMPLE}]\n```"),
    ];
    for raw in variants {
        let candidates = parse_candidates(&raw).unwrap();
        assert_eq!(candidates.len(), 1, "{raw}");
        assert_eq!(candidates[0].name, "storage-format");
        assert_eq!(candidates[0].tags, ["architecture"]);
    }
    for raw in ["[]", r#"{"tagline":"no name","content":"none"}"#] {
        assert!(parse_candidates(raw).unwrap().is_empty());
    }
    for raw in [
        " ",
        "lost response",
        "[{broken]",
        r#"[{"tagline":"no name","content":"none"}]"#,
        r#"{"name":"Bad-Name","tagline":"bad","content":"rationale"}"#,
        r#"{"name":"double--hyphen","tagline":"bad","content":"rationale"}"#,
        r#"{"name":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","tagline":"bad","content":"rationale"}"#,
        r#"{"name":"valid","tagline":"two\nlines","content":"rationale"}"#,
        r#"{"name":"valid","tagline":" ","content":"rationale"}"#,
        r#"{"name":"valid","tagline":"one","content":" "}"#,
    ] {
        assert!(parse_candidates(raw).is_err(), "{raw}");
    }
}

fn response(content: &str) -> Reply {
    Reply::Json {
        status: 200,
        body: json!({"choices":[{"message":{"role":"assistant","content":content}}]}).to_string(),
    }
}

fn loopback_client(server: &MockHttp) -> Client {
    Client::with_options(
        "fixture-key".into(),
        format!("http://{}/proxy", server.addr).parse().unwrap(),
        Duration::from_secs(5),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
}

#[tokio::test]
async fn deepseek_distill_and_filter_handle_wire_and_errors() {
    let server = MockHttp::start(vec![
        response(&format!("[{SAMPLE}]")),
        response("```json\n{\"decision\":\"ACCEPT\"}\n```"),
        response(r#"{"decision":"REJECT","reason":"duplicate"}"#),
        response(r#"{"decision":"accept"}"#),
        response(r#"{"reason":"unknown"}"#),
        Reply::Json {
            status: 200,
            body: r#"{"choices":[]}"#.into(),
        },
        Reply::Json {
            status: 400,
            body: r#"{"error":{"message":"fixture failure"}}"#.into(),
        },
    ]);
    let (_source, cancel) = CancelSource::new();
    let distiller = Distiller::new(Arc::new(loopback_client(&server)));
    let candidates = distiller
        .distill(&[message("user", "retain our choice")], &cancel)
        .await
        .unwrap();
    assert_eq!(candidates[0].name, "storage-format");
    let existing = [Entry::new("old-storage", "old decision", "例".repeat(301))];
    let candidate = Entry::new("new-storage", "new decision", "new rationale");
    let accepted = distiller
        .filter(&existing, &candidate, &cancel)
        .await
        .unwrap();
    assert_eq!(accepted.decision, FilterDecision::Accept);
    assert_eq!(accepted.reason, None);
    let rejected = distiller
        .filter(&existing, &candidate, &cancel)
        .await
        .unwrap();
    assert_eq!(rejected.decision, FilterDecision::Reject);
    assert_eq!(rejected.reason.as_deref(), Some("duplicate"));
    for _ in 0..2 {
        assert!(
            distiller
                .filter(&existing, &candidate, &cancel)
                .await
                .is_err()
        );
    }
    assert!(matches!(
        distiller.distill(&[], &cancel).await,
        Err(DistillError::NoChoices)
    ));
    assert!(matches!(
        distiller.filter(&[], &candidate, &cancel).await,
        Err(DistillError::Chat(_))
    ));
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 7);
    for request in requests.iter() {
        assert_eq!(request.path, "/proxy/chat/completions");
        let body: Value = serde_json::from_slice(&request.raw_body).unwrap();
        assert_eq!(body["model"], "deepseek-flash");
        assert_eq!(body["thinking"]["type"], "enabled");
        assert!(body.get("stream").is_none());
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["role"], "user");
        for message in messages {
            assert!(message.get("reasoning_content").is_none());
            assert!(message.get("predicted_next").is_none());
        }
    }
    let body: Value = serde_json::from_slice(&requests[1].raw_body).unwrap();
    let system = body["messages"][0]["content"].as_str().unwrap();
    let user = body["messages"][1]["content"].as_str().unwrap();
    assert!(system.contains("personal preference"));
    assert!(system.contains("temporary state"));
    assert!(user.contains(&format!(
        "- old-storage: old decision\n  content: {}…",
        "例".repeat(300)
    )));
    assert!(user.contains("name: new-storage\ntagline: new decision\ncontent: new rationale"));
}

#[tokio::test]
async fn distiller_propagates_failure_and_drops_in_flight_chat_on_cancel() {
    struct FailingChat;
    impl ChatClient for FailingChat {
        fn chat<'a>(&'a self, _: &'a ChatRequest) -> ChatFuture<'a> {
            Box::pin(async { Err(io::Error::other("fixture network failure").into()) })
        }
    }
    struct PendingChat {
        entered: Arc<tokio::sync::Notify>,
        dropped: Arc<tokio::sync::Notify>,
    }
    impl ChatClient for PendingChat {
        fn chat<'a>(&'a self, _: &'a ChatRequest) -> ChatFuture<'a> {
            struct Guard<'a>(&'a tokio::sync::Notify);
            impl Drop for Guard<'_> {
                fn drop(&mut self) {
                    self.0.notify_one();
                }
            }
            Box::pin(async {
                let _guard = Guard(&self.dropped);
                self.entered.notify_one();
                std::future::pending().await
            })
        }
    }
    let (source, cancel) = CancelSource::new();
    let failing = Distiller::new(Arc::new(FailingChat))
        .distill(&[], &cancel)
        .await;
    assert!(
        matches!(failing, Err(DistillError::Chat(error)) if error.to_string() == "fixture network failure")
    );
    let entered = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(tokio::sync::Notify::new());
    let distiller = Distiller::new(Arc::new(PendingChat {
        entered: entered.clone(),
        dropped: dropped.clone(),
    }));
    let task = tokio::spawn(async move { distiller.distill(&[], &cancel).await });
    entered.notified().await;
    source.cancel();
    assert!(matches!(task.await.unwrap(), Err(DistillError::Cancelled)));
    dropped.notified().await;
}

#[tokio::test]
async fn approved_distill_round_trips_into_next_session_index() {
    let fixture = Fixture::new();
    let store = fixture.open(40);
    let isolated = Fixture::new();
    let isolated = isolated.open(40);
    let server = MockHttp::start(vec![response(&format!(
        "[{SAMPLE},{{\"name\":\"unused\",\"tagline\":\"declined\",\"content\":\"declined by the user\"}}]"
    ))]);
    let distiller = Distiller::new(Arc::new(loopback_client(&server))).with_model("custom-model");
    let (source, cancel) = CancelSource::new();
    let candidates = distiller.distill(&[], &cancel).await.unwrap();
    let body: Value = serde_json::from_slice(&server.requests.lock().unwrap()[0].raw_body).unwrap();
    assert_eq!(body["model"], "custom-model");
    assert!(body.get("thinking").is_none());
    assert!(store.entries().is_empty());
    let accepted = candidates[0].clone();
    let declined: Candidate = candidates[1].clone();
    assert!(matches!(
        save_candidate(Some(&store), false, declined.clone(), 50, &cancel),
        Err(DistillError::SaveDisabled)
    ));
    assert!(matches!(
        save_candidate(None, true, declined.clone(), 50, &cancel),
        Err(DistillError::ProjectUnavailable)
    ));
    let stored = save_candidate(Some(&store), true, accepted, 50, &cancel).unwrap();
    let active = store.memory_dir().join("memory.jsonl");
    let bytes = std::fs::read(&active).unwrap();
    source.cancel();
    assert!(matches!(
        save_candidate(Some(&store), true, declined, 60, &cancel),
        Err(DistillError::Cancelled)
    ));
    assert_eq!(std::fs::read(&active).unwrap(), bytes);
    assert_eq!(stored.created_at, 50);
    assert_eq!(stored.updated_at, 50);
    assert!(!stored.auto_sourced);
    assert_eq!(stored.observe_count, 0);
    drop(store);
    let reopened = fixture.open(60);
    assert_eq!(reopened.entries(), [stored]);
    assert_eq!(reopened.entries()[0].tags, ["architecture"]);
    assert_eq!(
        reopened.entries()[0].content,
        "One stable record per durable decision."
    );
    assert!(isolated.entries().is_empty());
    let hook = MemoryHook::new(MemoryHookOptions {
        project: Some(Arc::new(reopened)),
        clock: Arc::new(|| 60),
        ..MemoryHookOptions::default()
    });
    hook.session_start().await;
    let frontier = hook
        .on_pre_prompt(
            PrePromptIn {
                user_text: "continue",
                history: &[],
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        frontier.prepend,
        [
            "<context source=\"memory.index\">\nProject memory index\n\n### architecture\n- storage-format: Keep a line per decision\n</context>"
        ]
    );
}
