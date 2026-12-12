#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{
    fs,
    path::{Path, PathBuf},
};

use arbitrate_core::pricing::search_cost;
use arbitrate_deepseek::Client;
use arbitrate_tools::{
    callbacks::CostSink,
    cancel::{CancelSource, ExecContext},
    permission::{Policy, Preference, Workflow},
    registry::{Registry, StreamDelta, ToolError},
    tools::{
        fimcomplete::FimComplete,
        think::{Settings, Think},
        websearch::WebSearch,
    },
};
use mock_http::{MockHttp, Reply};
use serde_json::{Value, json};

fn client(server: &MockHttp) -> Arc<Client> {
    Arc::new(
        Client::with_options(
            "fixture-key".into(),
            reqwest::Url::parse(&format!("http://{}", server.addr)).unwrap(),
            Duration::from_secs(5),
            reqwest::Client::builder().no_proxy(),
        )
        .unwrap()
        .with_sleeper(|_| std::future::ready(())),
    )
}

fn json_reply(status: u16, json: Value) -> Reply {
    Reply::Json {
        status,
        body: json.to_string(),
    }
}

fn sse(body: &str) -> Reply {
    Reply::Sse {
        chunks: vec![body.into()],
        delay_ms: 0,
    }
}

fn policy(path: &Path, workflow: Workflow) -> Arc<Policy> {
    let policy = Arc::new(Policy::new(path, Preference::Yolo).unwrap());
    policy.set_workflow(workflow);
    policy
}

fn analyze() -> ExecContext {
    ExecContext::new(policy(
        &std::env::current_dir().unwrap(),
        Workflow::PlanAnalyze,
    ))
}

#[derive(Default)]
struct Costs(Mutex<Vec<f64>>);
impl CostSink for Costs {
    fn record_flat_cost(&self, cost: f64) {
        self.0.lock().unwrap().push(cost);
    }
}

#[tokio::test]
async fn search_render_and_bill_only_success() {
    let server = MockHttp::start(vec![
        json_reply(429, json!({})),
        json_reply(
            200,
            json!({"results":[
                {"title":"First","url":"https://example.test/x","summary":"Short summary",
                 "site_name":"Site","date":"2026-12-10T23:00:00-08:00"},
                {"title":"Second","summary":" ","snippet":"fallback"},
                {"title":"Above count"}
            ]}),
        ),
        json_reply(401, json!({"error":{"message":"invalid token"}})),
        json_reply(200, json!({"results":[]})),
    ]);
    let costs = Arc::new(Costs::default());
    let mut registry = Registry::new();
    registry
        .register(Arc::new(WebSearch::new(
            client(&server),
            Some(costs.clone()),
        )))
        .unwrap();
    let ctx = analyze();
    let result = registry
        .dispatch(&ctx, "web_search", r#"{"query":"search","count":2}"#)
        .await
        .unwrap();
    assert!(
        result.contains("1. First (Site, 2026-12-10)\n   https://example.test/x\n   Short summary")
    );
    assert!(result.contains("2. Second\n   fallback"));
    assert!(result.contains("omitted"));
    assert!(!result.contains("Above count"));
    assert_eq!(*costs.0.lock().unwrap(), [search_cost(1)]);

    let error = registry
        .dispatch(&ctx, "web_search", r#"{"query":"search","count":0}"#)
        .await
        .unwrap();
    assert!(error.starts_with("[web_search: auth error]"));
    assert_eq!(*costs.0.lock().unwrap(), [search_cost(1)]);
    assert!(
        registry
            .dispatch(&ctx, "web_search", r#"{"query":"search"}"#)
            .await
            .unwrap()
            .contains("no results")
    );
    assert_eq!(*costs.0.lock().unwrap(), [search_cost(1), search_cost(1)]);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    for (request, count) in requests.iter().zip([2, 2, 10, 10]) {
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/v1/tools/search");
        assert_eq!(
            serde_json::from_str::<Value>(&request.body).unwrap(),
            json!({"query":"search","count":count})
        );
    }
}

#[tokio::test]
async fn search_validates_and_caps_summary() {
    let long_summary = "🍃".repeat(1250) + "never shown";
    let large_results = vec![json!({"title":"Topic","summary":long_summary}); 50];
    let server = MockHttp::start(vec![
        json_reply(200, json!({"results":[large_results[0].clone()]})),
        json_reply(200, json!({"results":large_results})),
    ]);
    let mut registry = Registry::new();
    registry
        .register(Arc::new(WebSearch::new(client(&server), None)))
        .unwrap();
    let ctx = analyze();
    for invalid in [
        json!({"query":" "}),
        json!({"query":"🍃".repeat(129)}),
        json!({"query":"x","count":51}),
    ] {
        assert!(matches!(
            registry
                .dispatch(&ctx, "web_search", &invalid.to_string())
                .await,
            Err(ToolError::InvalidArgs(_))
        ));
    }
    assert!(server.requests.lock().unwrap().is_empty());
    let input = json!({"query":"世".repeat(128),"count":50});
    let first = registry
        .dispatch(&ctx, "web_search", &input.to_string())
        .await
        .unwrap();
    assert_eq!(first.matches('🍃').count(), 1200);
    assert!(first.contains('…'));
    assert!(!first.contains("never shown"));
    let capped = registry
        .dispatch(&ctx, "web_search", &input.to_string())
        .await
        .unwrap();
    assert!(capped.len() <= 64 * 1024);
    assert!(capped.contains("omitted"));
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-fim-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(arbitrate_core::paths::canonical_project_root(&path).unwrap())
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn fim_slices_and_preserves_file() {
    let server = MockHttp::start(vec![
        json_reply(
            200,
            json!({"choices":[{"text":"updated"}],"usage":{"completion_tokens":2}}),
        ),
        json_reply(200, json!({"choices":[{"text":"eof"}]})),
        json_reply(200, json!({"choices":[]})),
    ]);
    let dir = TempDir::new();
    let file = dir.0.join("fixture.txt");
    fs::write(&file, "heading BEGINoldEND trailing").unwrap();
    let mut registry = Registry::new();
    registry
        .register(Arc::new(FimComplete::new(
            client(&server),
            "startup-model".into(),
        )))
        .unwrap();
    let ctx = ExecContext::new(policy(&dir.0, Workflow::None));
    let bounded = registry.dispatch(&ctx, "fim_complete", r#"{"path":"fixture.txt","before_marker":"BEGIN","after_marker":"END","max_tokens":4096}"#).await.unwrap();
    assert!(bounded.contains(r#""old_string":"BEGINoldEND""#));
    assert!(bounded.contains(r#""new_string":"BEGINupdatedEND""#));
    let eof = registry
        .dispatch(
            &ctx,
            "fim_complete",
            r#"{"path":"fixture.txt","before_marker":"BEGIN","max_tokens":-1}"#,
        )
        .await
        .unwrap();
    assert!(eof.contains(r#""old_string":"BEGINoldEND trailing""#));
    assert!(eof.contains(r#""new_string":"BEGINeof""#));
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "heading BEGINoldEND trailing"
    );
    assert!(
        registry
            .dispatch(
                &ctx,
                "fim_complete",
                r#"{"path":"fixture.txt","before_marker":"BEGIN"}"#
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("no choices")
    );
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests[0].path, "/beta/completions");
    assert_eq!(
        serde_json::from_str::<Value>(&requests[0].body).unwrap(),
        json!({"model":"startup-model","max_tokens":2048,"prompt":"heading BEGIN","suffix":"END trailing"})
    );
    assert_eq!(
        serde_json::from_str::<Value>(&requests[1].body).unwrap(),
        json!({"model":"startup-model","max_tokens":256,"prompt":"heading BEGIN"})
    );
}

#[tokio::test]
async fn fim_rejects_invalid_context_without_request() {
    let server = MockHttp::start(vec![]);
    let dir = TempDir::new();
    fs::write(dir.0.join("file.txt"), b"BEGIN BEGIN END").unwrap();
    fs::write(dir.0.join("bad.txt"), b"BEGIN\x00\xff").unwrap();
    fs::write(dir.0.join("long.txt"), vec![b'a'; 1024 * 1024 + 1]).unwrap();
    let mut registry = Registry::new();
    registry
        .register(Arc::new(FimComplete::new(client(&server), String::new())))
        .unwrap();
    let ctx = ExecContext::new(policy(&dir.0, Workflow::None));
    for args in [
        r#"{"path":"file.txt","before_marker":"BEGIN","after_marker":"END"}"#,
        r#"{"path":"file.txt","before_marker":"END","after_marker":"BEGIN"}"#,
        r#"{"path":"bad.txt","before_marker":"BEGIN"}"#,
        r#"{"path":"long.txt","before_marker":"BEGIN"}"#,
    ] {
        assert!(registry.dispatch(&ctx, "fim_complete", args).await.is_err());
    }
    let blocked = registry
        .dispatch(
            &analyze(),
            "fim_complete",
            r#"{"path":"nonexistent","before_marker":"BEGIN"}"#,
        )
        .await
        .unwrap_err();
    assert!(blocked.is_denied());
    assert!(server.requests.lock().unwrap().is_empty());
}

const CHUNKS: &str = concat!(
    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"analysis text\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"content\":\"answer text\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"usage\":{\"prompt_tokens\":6,\"completion_tokens\":7}}\n\n",
    "data: [DONE]\n\n",
);
const PARTIAL: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";

#[tokio::test]
async fn think_compares_streamed_and_buffered_result() {
    let server = MockHttp::start(vec![
        json_reply(
            200,
            json!({"choices":[{"message":{"role":"assistant","reasoning_content":"analysis text","content":"answer text"},"finish_reason":"stop"}],"usage":{"prompt_tokens":6,"completion_tokens":7}}),
        ),
        sse(CHUNKS),
    ]);
    let count = Arc::new(AtomicUsize::new(0));
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Think::new(
            client(&server),
            Arc::new({
                let count = count.clone();
                move || {
                    count.fetch_add(1, Ordering::Relaxed);
                    Settings {
                        model: "active-model".into(),
                        effort: "high".into(),
                    }
                }
            }),
        )))
        .unwrap();
    let ctx = analyze();
    let input = r#"{"task":"Review this","reflect":true,"context":"The diff"}"#;
    let buffered = registry.dispatch(&ctx, "think", input).await.unwrap();
    let mut deltas = Vec::new();
    let streamed = registry
        .dispatch_stream(&ctx, "think", input, &mut |delta| {
            deltas.push(delta);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(streamed, buffered);
    assert!(streamed.contains("active-model"));
    assert_eq!(
        deltas,
        vec![
            StreamDelta {
                delta: "analysis text".into(),
                reasoning: true
            },
            StreamDelta {
                delta: "answer text".into(),
                reasoning: false
            },
        ]
    );
    assert_eq!(count.load(Ordering::Relaxed), 2);
    for request in server.requests.lock().unwrap().iter() {
        let payload: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(payload["model"], "active-model");
        assert_eq!(payload["reasoning_effort"], "max");
        assert_eq!(payload["thinking"]["type"], "enabled");
        assert_eq!(payload["messages"].as_array().unwrap().len(), 2);
        assert_eq!(payload["messages"][0]["role"], "system");
        assert!(
            payload["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("code-review")
        );
        assert_eq!(
            payload["messages"][1],
            json!({"role":"user","content":"Review this\n\n--- context ---\nThe diff"})
        );
        assert!(payload.get("tools").is_none());
    }
}

#[tokio::test]
async fn think_rejects_failed_or_missing_terminal() {
    let server = MockHttp::start(vec![
        sse(&format!("{PARTIAL}data: {{broken\n\n")),
        sse(PARTIAL),
        Reply::Truncated {
            status: 200,
            prefix: PARTIAL.as_bytes().to_vec(),
            missing: 32,
        },
        json_reply(200, json!({"choices":[]})),
    ]);
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Think::new(
            client(&server),
            Arc::new(Settings::default),
        )))
        .unwrap();
    let ctx = analyze();
    for expected in ["decode_error:", "finish reason", "stream_error:"] {
        let error = registry
            .dispatch_stream(&ctx, "think", r#"{"task":"reason"}"#, &mut |_| Ok(()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    assert!(
        registry
            .dispatch(&ctx, "think", r#"{"task":"reason"}"#)
            .await
            .unwrap_err()
            .to_string()
            .contains("no choices")
    );
}

#[tokio::test]
async fn think_stops_after_push_failure_or_cancel() {
    for cancelled in [false, true] {
        let (disconnected, observed) = std::sync::mpsc::channel();
        let server = MockHttp::start(vec![Reply::SseUntilDisconnect {
            chunks: vec![PARTIAL.into()],
            body_sent: None,
            disconnected,
        }]);
        let (source, signal) = CancelSource::new();
        let ctx = ExecContext::with_cancel(
            policy(&std::env::current_dir().unwrap(), Workflow::PlanAnalyze),
            signal,
        );
        let mut registry = Registry::new();
        registry
            .register(Arc::new(Think::new(
                client(&server),
                Arc::new(Settings::default),
            )))
            .unwrap();
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            registry.dispatch_stream(&ctx, "think", r#"{"task":"reason"}"#, &mut |_| {
                if cancelled {
                    source.cancel();
                    Ok(())
                } else {
                    Err(ToolError::Execution("sink failed".into()))
                }
            }),
        )
        .await
        .unwrap()
        .unwrap_err();
        if cancelled {
            assert!(error.is_cancelled());
        } else {
            assert_eq!(error.to_string(), "sink failed");
        }
        tokio::task::spawn_blocking(move || observed.recv_timeout(Duration::from_secs(2)))
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn think_uses_live_settings_and_preserves_utf8_prefixes() {
    let reasoning = "r".repeat(3999) + "👋 ignored";
    let answer = "答".repeat(1400);
    let chunks = [
        json!({"choices":[{"delta":{"reasoning_content":"r".repeat(3999)}}]}),
        json!({"choices":[{"delta":{"reasoning_content":"👋"}}]}),
        json!({"choices":[{"delta":{"reasoning_content":" ignored"}}]}),
        json!({"choices":[{"delta":{"content":answer},"finish_reason":"stop"}]}),
    ];
    let sse_body = chunks
        .iter()
        .map(|value| format!("data: {value}\n\n"))
        .collect::<String>()
        + "data: [DONE]\n\n";
    let server = MockHttp::start(vec![
        json_reply(
            200,
            json!({"choices":[{"message":{"reasoning_content":reasoning,"content":answer}}]}),
        ),
        sse(&sse_body),
    ]);
    let settings = Arc::new(Mutex::new(Settings {
        model: String::new(),
        effort: "off".into(),
    }));
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Think::new(
            client(&server),
            Arc::new({
                let settings = settings.clone();
                move || settings.lock().unwrap().clone()
            }),
        )))
        .unwrap();
    let ctx = analyze();
    let input = r#"{"task":"reason"}"#;
    let buffered = registry.dispatch(&ctx, "think", input).await.unwrap();
    *settings.lock().unwrap() = Settings {
        model: "reselected".into(),
        effort: "max".into(),
    };
    let streamed = registry
        .dispatch_stream(&ctx, "think", input, &mut |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(
        buffered.lines().skip(1).collect::<Vec<_>>(),
        streamed.lines().skip(1).collect::<Vec<_>>()
    );
    assert_eq!(
        streamed.matches('r').count()
            - streamed.replace(&"r".repeat(3999), "").matches('r').count(),
        3999
    );
    assert_eq!(streamed.matches('答').count(), 1333);
    assert!(streamed.contains("[truncated 12 bytes]"));
    assert!(streamed.contains("[truncated 201 bytes]"));
    let requests = server.requests.lock().unwrap();
    for (request, (model, effort)) in requests
        .iter()
        .zip([("deepseek-flash", "high"), ("reselected", "max")])
    {
        let request: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(request["model"], model);
        assert_eq!(request["reasoning_effort"], effort);
    }
}

#[tokio::test]
async fn fim_edit_arguments_apply_nonempty_adjacent_and_eof_gaps() {
    use arbitrate_tools::{
        fsobserve::Store,
        tools::{edit::EditFile, read::ReadFile},
    };

    let server = MockHttp::start(
        (0..3)
            .map(|_| json_reply(200, json!({"choices":[{"text":"generated"}]})))
            .collect(),
    );
    let store = Arc::new(Store::default());
    let dir = TempDir::new();
    let file = dir.0.join("fixture.txt");
    let ctx = ExecContext::new(policy(&dir.0, Workflow::None));
    let mut registry = Registry::new();
    registry
        .register(Arc::new(FimComplete::new(client(&server), String::new())))
        .unwrap();
    registry
        .register(Arc::new(EditFile::new(store.clone(), None)))
        .unwrap();
    registry
        .register(Arc::new(ReadFile::new(store, 200, 32 * 1024)))
        .unwrap();
    for (initial, after, expected) in [
        (
            "header BEGINoldEND trailing",
            Some("END"),
            "header BEGINgeneratedEND trailing",
        ),
        (
            "header BEGINEND trailing",
            Some("END"),
            "header BEGINgeneratedEND trailing",
        ),
        ("header BEGINold trailing", None, "header BEGINgenerated"),
    ] {
        fs::write(&file, initial).unwrap();
        registry
            .dispatch(&ctx, "read", r#"{"path":"fixture.txt"}"#)
            .await
            .unwrap();
        let mut args = json!({"path":"fixture.txt","before_marker":"BEGIN"});
        if let Some(after) = after {
            args["after_marker"] = json!(after);
        }
        let result = registry
            .dispatch(&ctx, "fim_complete", &args.to_string())
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), initial);
        let edit_args = result.lines().last().unwrap();
        registry.dispatch(&ctx, "edit", edit_args).await.unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), expected);
    }
}
