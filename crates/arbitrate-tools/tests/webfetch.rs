use std::sync::Arc;

use arbitrate_tools::{
    cancel::{CancelSource, ExecContext},
    permission::{Policy, Preference, Workflow},
    registry::{Registry, ToolError},
    tools::webfetch::{WebFetch, WebFetchOptions},
};
use serde_json::json;

fn policy() -> Arc<Policy> {
    let policy = Arc::new(Policy::new(std::env::current_dir().unwrap(), Preference::Yolo).unwrap());
    policy.set_workflow(Workflow::PlanAnalyze);
    policy
}

#[tokio::test]
async fn production_dispatch_rejects_unsafe_urls_in_analysis() {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(WebFetch::new(WebFetchOptions::default())))
        .unwrap();
    let ctx = ExecContext::new(policy());
    for (url, category) in [
        ("http://example.test", "blocked scheme"),
        ("file:///tmp/plan", "blocked scheme"),
        ("https://localhost.", "blocked target"),
        ("https://example.test:22", "blocked port"),
        ("https://0x7f.1", "blocked target"),
        ("https://[::ffff:8.8.8.8]", "blocked target"),
        ("https://[fe80::1]", "blocked target"),
        ("https://100.64.1.1", "blocked target"),
        ("https://255.255.255.255", "blocked target"),
        ("https://credential:secret@example.test", "invalid url"),
        ("/relative/only", "invalid url"),
    ] {
        let output = registry
            .dispatch(&ctx, "webfetch", &json!({"url":url}).to_string())
            .await
            .unwrap();
        assert!(
            output.starts_with(&format!("[webfetch: {category}]")),
            "{url}: {output}"
        );
        assert!(!output.contains("credential:secret"));
    }
}

#[tokio::test]
async fn malformed_and_cancelled_calls_fail_before_network() {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(WebFetch::new(WebFetchOptions {
            allow_http: true,
            ..Default::default()
        })))
        .unwrap();
    let ctx = ExecContext::new(policy());
    for args in [
        "[]",
        r#"{"url":" "}"#,
        r#"{"url":"https://example.test","max_bytes":-1}"#,
        r#"{"url":"https://example.test","max_bytes":1023}"#,
        r#"{"url":"https://example.test","max_bytes":262145}"#,
        r#"{"url":"https://example.test","headers":{"Authorization":"secret"}}"#,
        r#"{"url":"https://example.test","max_bytes":"65536"}"#,
    ] {
        assert!(matches!(
            registry.dispatch(&ctx, "webfetch", args).await,
            Err(ToolError::InvalidArgs(_))
        ));
    }
    let (source, signal) = CancelSource::new();
    source.cancel();
    let ctx = ExecContext::with_cancel(policy(), signal);
    let error = registry
        .dispatch(&ctx, "webfetch", r#"{"url":"http://example.test"}"#)
        .await
        .unwrap_err();
    assert!(error.is_cancelled());
}

#[tokio::test]
async fn http_opt_in_keeps_destination_checks_and_accepts_byte_boundaries() {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(WebFetch::new(WebFetchOptions {
            allow_http: true,
            ..Default::default()
        })))
        .unwrap();
    let ctx = ExecContext::new(policy());
    for args in [
        json!({"url":"http://127.0.0.1"}),
        json!({"url":"http://127.0.0.1:443","max_bytes":0}),
        json!({"url":"http://127.0.0.1:8080","max_bytes":1024}),
        json!({"url":"http://127.0.0.1:8443","max_bytes":262144}),
    ] {
        let output = registry
            .dispatch(&ctx, "webfetch", &args.to_string())
            .await
            .unwrap();
        assert!(output.starts_with("[webfetch: blocked target]"), "{output}");
    }
    let output = registry
        .dispatch(&ctx, "webfetch", r#"{"url":"http://127.0.0.1:81"}"#)
        .await
        .unwrap();
    assert!(output.starts_with("[webfetch: blocked port]"), "{output}");
}
