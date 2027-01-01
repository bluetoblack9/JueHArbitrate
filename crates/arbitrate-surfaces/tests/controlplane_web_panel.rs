mod web_support;

use std::{path::Path, sync::Arc, time::Duration};

use arbitrate_agent::{
    AgentConfig, Lane,
    session::{SessionBuilder, Storage},
};
use arbitrate_core::paths::Paths;
use arbitrate_llm::{ChatRequest, Event as ModelEvent, Provider, ProviderFuture, TurnDone};
use arbitrate_state::{
    session::{Session, Store},
    subagents::{Event, SubagentStore, Tokens},
};
use arbitrate_surfaces::controlplane::{Binding, BindingStore, ConvID};
use arbitrate_tools::{
    cancel::{CancelSource, ExecContext},
    permission::Preference,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, watch};
use web_support::*;

fn bind(paths: &Paths, native: &str, project: &Path, session_id: &str) {
    BindingStore::open_at(paths.serve_bindings())
        .put(Binding {
            conv_id: ConvID::parse(&format!("web:{native}")).unwrap(),
            project_path: project.to_str().unwrap().into(),
            session_id: session_id.into(),
            yolo: false,
            updated_at: 0,
        })
        .unwrap();
}

fn start_event(sid: &str, parent: &str, started: i64) -> Event {
    Event::started(
        sid.into(),
        started,
        parent.into(),
        0,
        "explore".into(),
        "inspect handlers".into(),
        None,
    )
}

async fn get(server: &Server, conv: &str, path: &str) -> Response {
    request(
        server.addr,
        "GET",
        path,
        &[("Authorization", BEARER), ("X-Seek-Conversation", conv)],
        &[],
    )
    .await
}

#[tokio::test]
async fn subagents_validates_before_reading_the_bound_project() {
    let temp = TempDir::new("panel-validation");
    let paths = Paths::from_root(temp.path().join("home"));
    let server = start(&paths).await;
    for (method, path, headers, status) in [
        ("POST", "/subagents", &[][..], 401),
        ("POST", "/subagents", &[("Authorization", BEARER)][..], 405),
        (
            "GET",
            "/subagents?conv=a.b",
            &[("Authorization", BEARER)][..],
            400,
        ),
        (
            "GET",
            "/events?topic=unknown",
            &[("Authorization", BEARER)][..],
            400,
        ),
    ] {
        let reply = request(server.addr, method, path, headers, &[]).await;
        assert_eq!(reply.status, status, "{method} {path}");
        assert!(reply.json()["error"].is_string());
    }
    for path in ["/subagents", "/events?topic=subagents"] {
        let unbound = get(&server, "panel", path).await;
        assert_eq!(unbound.status, 400);
        assert!(unbound.json()["error"].as_str().unwrap().contains("/bind"));
    }
    std::fs::create_dir_all(paths.serve_bindings().parent().unwrap()).unwrap();
    std::fs::write(paths.serve_bindings(), b"bad binding JSON").unwrap();
    for path in ["/subagents", "/events?topic=subagents"] {
        let failure = get(&server, "panel", path).await;
        assert_eq!(failure.status, 500);
        assert!(failure.json()["error"].is_string());
    }
    server.stop().await;
}

#[tokio::test]
async fn project_list_filters_parent_and_detail_uses_the_indexed_parent() {
    let temp = TempDir::new("panel-list");
    let paths = Paths::from_root(temp.path().join("home"));
    bind(
        &paths,
        "panel",
        temp.path(),
        "20270101-010101-0000000000000019",
    );
    let server = start(&paths).await;
    assert_eq!(get(&server, "panel", "/subagents").await.json(), json!([]));

    let store = SubagentStore::new(&paths, temp.path());
    store
        .append_event(&start_event(
            "20270101-010101-0000000000000018",
            "20270101-010101-0000000000000010",
            10,
        ))
        .unwrap();
    store
        .append_event(
            &start_event(
                "20270101-010101-0000000000000017",
                "20270101-010101-0000000000000011",
                -1,
            )
            .with_background(true),
        )
        .unwrap();
    store
        .append_event(&Event::completed(
            "20270101-010101-0000000000000017".into(),
            0,
            Tokens {
                prompt: 12,
                ..Tokens::default()
            },
        ))
        .unwrap();
    store
        .append_event(&Event::notified(
            "20270101-010101-0000000000000017".into(),
            1,
        ))
        .unwrap();
    let expected = json!({
        "sub_sid": "20270101-010101-0000000000000017", "parent_sid": "20270101-010101-0000000000000011", "parent_turn": 0,
        "type": "explore", "description": "inspect handlers", "status": "completed",
        "started_at": "1969-12-31T23:59:59Z", "ended_at": "1970-01-01T00:00:00Z",
        "background": true, "notified": true,
        "tokens": {"prompt": 12, "completion": 0, "cache_hit": 0}
    });
    let list = get(&server, "panel", "/subagents").await.json();
    assert_eq!(list[0]["sub_sid"], "20270101-010101-0000000000000018");
    assert_eq!(list[1], expected);
    assert_eq!(
        get(
            &server,
            "panel",
            "/subagents?parent=20270101-010101-0000000000000011"
        )
        .await
        .json(),
        json!([expected])
    );
    assert_eq!(
        get(&server, "panel", "/subagents?parent=missing")
            .await
            .json(),
        json!([])
    );
    assert_eq!(
        get(&server, "panel", "/subagents?parent=20270101-010101-0000000000000010&sub=20270101-010101-0000000000000017")
            .await
            .json(),
        json!({"sub": expected, "last_assistant": ""})
    );
    let missing = get(&server, "panel", "/subagents?sub=..%2Fmissing").await;
    assert_eq!(missing.status, 404);
    assert!(missing.json()["error"].is_string());

    let transcript = store
        .transcript_path(
            "20270101-010101-0000000000000011",
            "20270101-010101-0000000000000017",
        )
        .unwrap();
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(transcript, b"not a transcript header\n").unwrap();
    let failed_detail = get(
        &server,
        "panel",
        "/subagents?sub=20270101-010101-0000000000000017",
    )
    .await;
    assert_eq!(failed_detail.status, 500);
    assert!(failed_detail.json()["error"].is_string());
    std::fs::rename(store.index_path(), store.index_path().with_extension("old")).unwrap();
    std::fs::create_dir(store.index_path()).unwrap();
    let failed_list = get(&server, "panel", "/subagents").await;
    assert_eq!(failed_list.status, 500);
    assert!(failed_list.json()["error"].is_string());
    server.stop().await;
}

struct HeldAnswer(Notify);

impl Provider for HeldAnswer {
    fn name(&self) -> &str {
        "panel-fixture"
    }

    fn chat_stream<'a>(
        &'a self,
        _request: &'a ChatRequest,
        _cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        Box::pin(async move {
            self.0.notified().await;
            let (send, recv) = mpsc::channel(2);
            for event in [
                ModelEvent::TextDelta("final background findings".into()),
                ModelEvent::TurnDone(TurnDone {
                    finish_reason: "stop".into(),
                    input_tokens: 12,
                    output_tokens: 3,
                    cached_input_tokens: 8,
                }),
            ] {
                send.send(event).await.unwrap();
            }
            Ok(recv)
        })
    }
}

async fn next_topic(stream: &mut Events, event: &str) -> Value {
    let (name, payload) = stream.next().await;
    assert_eq!(name, "subagents");
    assert_eq!(payload["topic"], "subagents");
    assert_eq!(payload["event"], event);
    assert!(payload.get("conv").is_none());
    payload["sub"].clone()
}

#[tokio::test]
async fn background_agent_updates_the_panel_and_commits_the_detail_transcript() {
    let temp = TempDir::new("panel-background");
    let paths = Paths::from_root(temp.path().join("home"));
    let provider = Arc::new(HeldAnswer(Notify::new()));
    let cfg = AgentConfig::new(Lane::Provider(provider.clone()), "model");
    let (cancel_source, cancel) = CancelSource::new();
    let rt = SessionBuilder::new(&paths, temp.path(), cfg, Preference::Deny, "day")
        .unwrap()
        .start(
            Storage::Create {
                store: Store::at(paths.sessions()).unwrap(),
                session: Session::new("model", "", "", false, false).unwrap(),
            },
            &cancel,
        )
        .await
        .unwrap();
    bind(&paths, "panel", temp.path(), &rt.id);
    let server = start(&paths).await;
    let mut stream = events(server.addr, "/events?conv=panel&topic=subagents").await;
    let snapshot = get(&server, "panel", "/subagents").await;
    assert_eq!(snapshot.status, 200);
    assert_eq!(snapshot.json(), json!([]));

    let ctx = ExecContext::new(rt.policy().clone());
    let handle = tokio::time::timeout(
        Duration::from_secs(8),
        rt.tools.registry().dispatch(
            &ctx,
            "agent",
            r#"{"description":"panel e2e scan","prompt":"inspect","subagent_type":"explore","run_in_background":true}"#,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        handle.starts_with("[agent: background started sub-sid="),
        "{handle}"
    );
    let started = next_topic(&mut stream, "started").await;
    assert_eq!(started["status"], "active");
    assert_eq!(started["description"], "panel e2e scan");
    assert_eq!(started["background"], true);
    assert_eq!(started["parent_sid"], rt.id);
    assert_eq!(started["type"], "explore");
    assert!(started.get("ended_at").is_none());
    assert!(started.get("tokens").is_none());

    provider.0.notify_one();
    let completed = next_topic(&mut stream, "completed").await;
    assert_eq!(completed["sub_sid"], started["sub_sid"]);
    assert_eq!(completed["status"], "completed");
    assert_eq!(
        completed["tokens"],
        json!({"prompt": 12, "completion": 3, "cache_hit": 8})
    );
    assert_eq!(
        get(&server, "panel", "/subagents").await.json(),
        json!([completed])
    );

    let sid = completed["sub_sid"].as_str().unwrap();
    let detail = get(&server, "panel", &format!("/subagents?sub={sid}")).await;
    assert_eq!(detail.status, 200);
    assert_eq!(
        detail.json(),
        json!({"sub": completed, "last_assistant": "final background findings"})
    );
    drop(stream);
    server.stop().await;
    assert!(rt.shutdown().await.is_empty());
    drop(cancel_source);
}

#[tokio::test]
async fn subscription_pins_project_and_notified_only_changes_the_snapshot() {
    let temp = TempDir::new("panel-projects");
    let paths = Paths::from_root(temp.path().join("home"));
    let a = temp.path().join("project-a");
    let b = temp.path().join("project-b");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    bind(&paths, "one", &a, "20270101-010101-0000000000000012");
    bind(&paths, "two", &b, "20270101-010101-0000000000000013");
    let store_a = SubagentStore::new(&paths, &a);
    let store_b = SubagentStore::new(&paths, &b);
    store_a
        .append_event(&start_event(
            "20270101-010101-0000000000000014",
            "20270101-010101-0000000000000012",
            10,
        ))
        .unwrap();

    let server = start(&paths).await;
    let mut stream_a = events(server.addr, "/events?conv=one&topic=subagents").await;
    let mut stream_b = events(server.addr, "/events?conv=two&topic=subagents").await;
    let mut ordinary = events(server.addr, "/events?conv=one").await;
    store_a
        .append_event(
            &start_event(
                "20270101-010101-0000000000000015",
                "20270101-010101-0000000000000012",
                11,
            )
            .with_background(true),
        )
        .unwrap();
    store_b
        .append_event(&start_event(
            "20270101-010101-0000000000000016",
            "20270101-010101-0000000000000013",
            12,
        ))
        .unwrap();
    assert_eq!(
        next_topic(&mut stream_a, "started").await["sub_sid"],
        "20270101-010101-0000000000000015"
    );
    assert_eq!(
        next_topic(&mut stream_b, "started").await["sub_sid"],
        "20270101-010101-0000000000000016"
    );

    store_a
        .append_event(&Event::completed(
            "20270101-010101-0000000000000015".into(),
            13,
            Tokens::default(),
        ))
        .unwrap();
    store_a
        .append_event(&Event::notified(
            "20270101-010101-0000000000000015".into(),
            14,
        ))
        .unwrap();
    let completed = next_topic(&mut stream_a, "completed").await;
    assert!(completed.get("tokens").is_none());
    assert!(completed.get("notified").is_none());
    assert_eq!(
        get(&server, "one", "/subagents").await.json()[0]["notified"],
        true
    );

    bind(&paths, "one", &b, "20270101-010101-0000000000000013");
    let mut reconnected = events(server.addr, "/events?conv=one&topic=subagents").await;
    assert_eq!(
        get(&server, "one", "/subagents").await.json()[0]["sub_sid"],
        "20270101-010101-0000000000000016"
    );
    store_a
        .append_event(&Event::killed(
            "20270101-010101-0000000000000014".into(),
            15,
        ))
        .unwrap();
    store_b
        .append_event(&Event::failed(
            "20270101-010101-0000000000000016".into(),
            16,
            "timeout".into(),
        ))
        .unwrap();
    assert_eq!(
        next_topic(&mut stream_a, "killed").await["sub_sid"],
        "20270101-010101-0000000000000014"
    );
    let b_failure = next_topic(&mut stream_b, "failed").await;
    assert_eq!(b_failure["reason"], "timeout");
    assert_eq!(next_topic(&mut reconnected, "failed").await, b_failure);
    // A chat frame is a positive barrier. The plain tab must have no earlier topic
    // frames, and both topic tabs keep receiving chat even across a project switch.
    let conv = ConvID::new("web", "one").unwrap();
    server.web.push_handle().reply(&conv, "for every tab");
    for tab in [&mut ordinary, &mut stream_a, &mut reconnected] {
        let (event, data) = tab.next().await;
        assert_eq!(event, "");
        assert_eq!(data, json!({"conv": "web:one", "text": "for every tab"}));
    }

    drop((stream_a, stream_b, ordinary, reconnected));
    server.stop().await;
}

#[tokio::test]
async fn orphaned_and_promoted_rows_keep_resume_and_worktree_fields() {
    let tmp = TempDir::new("lifecycle");
    let paths = Paths::from_root(tmp.path().join("home"));
    let parent = "20270101-010101-0000000000000001";
    let orphan = "20270101-010101-0000000000000002";
    let promoted = "20270101-010101-0000000000000004";
    let resumed = "20270101-010101-0000000000000003";
    bind(&paths, "panel", tmp.path(), parent);
    let store = SubagentStore::new(&paths, tmp.path());
    let server = start(&paths).await;
    for (child, event, status) in [
        (orphan, Event::orphaned(orphan.into(), 2), "orphaned"),
        (promoted, Event::promoted(promoted.into(), 3), "promoted"),
    ] {
        store
            .append_event(
                &Event::started(
                    child.into(),
                    event.ts - 1,
                    parent.into(),
                    3,
                    "explore".into(),
                    "task".into(),
                    Some(tmp.path().to_owned()),
                )
                .with_resumed_from(Some(resumed.into())),
            )
            .unwrap();
        if child == promoted {
            store
                .append_event(&Event::completed(child.into(), 2, Tokens::default()))
                .unwrap();
        }
        store.append_event(&event).unwrap();
        let rows = get(&server, "panel", "/subagents").await.json();
        assert_eq!(rows[0]["status"], status);
        assert_eq!(rows[0]["worktree_path"], json!(tmp.path()));
        assert_eq!(rows[0]["resumed_from"], resumed);
        assert_eq!(rows[0]["parent_turn"], 3);
    }
    server.stop().await;
}

#[test]
fn frozen_page_has_a_separate_project_subscription_and_refreshes_open_details() {
    let page = include_str!("../../../assets/webfrontend.html");
    assert_eq!(page.matches("new EventSource(").count(), 2);
    let topic = page
        .split_once("function syncTopicStream()")
        .unwrap()
        .1
        .split_once("\n}")
        .unwrap()
        .0;
    for fragment in [
        "topicProject !== boundProject",
        "topicES.close()",
        "&topic=subagents",
        "topicES.addEventListener('subagents'",
        "if (agOpen === m.sub.sub_sid) openAgent(m.sub.sub_sid)",
    ] {
        assert!(topic.contains(fragment), "{fragment}");
    }
    assert!(!topic.contains("topicES.onmessage"));
}
