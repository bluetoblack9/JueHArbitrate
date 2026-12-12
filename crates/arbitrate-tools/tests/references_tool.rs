use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use arbitrate_core::paths::canonical_project_root;
use arbitrate_tools::cancel::{CancelSource, ExecContext};
use arbitrate_tools::lspclient::{
    Client, LauncherFn, LspError, Manager, path_to_uri, read_message, write_message,
};
use arbitrate_tools::permission::{Policy, Preference, Workflow};
use arbitrate_tools::registry::{Registry, ToolError};
use arbitrate_tools::tools::references::{References, trusted_launcher};
use serde_json::{Value, json};
use tokio::io::BufReader;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "arbitrate-refs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(canonical_project_root(&path).unwrap())
    }
    fn write(&self, name: &str, contents: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, contents).unwrap();
        path
    }
    fn context(&self) -> ExecContext {
        ExecContext::new(Arc::new(Policy::new(&self.0, Preference::Ask).unwrap()))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[derive(Default)]
struct Server {
    calls: AtomicUsize,
    events: Mutex<Vec<Value>>,
    locations: Vec<Value>,
}
impl Server {
    fn launcher(self: Arc<Self>) -> LauncherFn {
        Arc::new(move |lang, launch| {
            self.calls.fetch_add(1, Ordering::Relaxed);
            assert_eq!(lang.id, "go");
            let server = self.clone();
            Box::pin(async move {
                let (left, right) = tokio::io::duplex(16 * 1024);
                let (reader, writer) = tokio::io::split(left);
                let client = Client::from_io(reader, writer);
                launch.track(client.clone());
                let (reader, mut writer) = tokio::io::split(right);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(reader);
                    while let Ok(body) = read_message(&mut reader).await {
                        let message: Value = serde_json::from_slice(&body).unwrap();
                        server.events.lock().unwrap().push(message.clone());
                        let result = match message["method"].as_str().unwrap_or_default() {
                            "initialize" => json!({"capabilities":{}}),
                            "textDocument/references" => json!(server.locations),
                            "shutdown" => Value::Null,
                            "exit" => break,
                            _ => continue,
                        };
                        let reply = json!({"jsonrpc":"2.0","id":message["id"],"result":result});
                        if write_message(&mut writer, &serde_json::to_vec(&reply).unwrap())
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                Ok(client)
            })
        })
    }
}

fn registry(root: &Path, launcher: LauncherFn) -> (Registry, Arc<Manager>) {
    let manager = Arc::new(Manager::with_launcher(root, launcher));
    let mut registry = Registry::new();
    registry
        .register(Arc::new(References::new(manager.clone())))
        .unwrap();
    (registry, manager)
}

fn location(path: &Path, line: u32, character: u32) -> Value {
    json!({"uri":path_to_uri(path),"range":{"start":{"line":line,"character":character},"end":{"line":line,"character":character}}})
}

#[tokio::test]
async fn resolves_utf16_positions_and_decodes_project_snippets() {
    let fixture = Fixture::new();
    let outside = Fixture::new();
    fixture.write("source.go", "// test\n😀 Search here\n".as_bytes());
    let local = fixture.write("a b中.go", b"package x\nCallSearch()\n");
    let secret = outside.write("outside.go", b"OUTSIDE_SNIPPET\n");
    let server = Arc::new(Server {
        locations: vec![location(&local, 1, 4), location(&secret, 0, 0)],
        ..Server::default()
    });
    let (registry, manager) = registry(&fixture.0, server.clone().launcher());
    let ctx = fixture.context();
    ctx.policy().set_workflow(Workflow::PlanAnalyze);
    let answer = registry
        .dispatch(
            &ctx,
            "references",
            r#"{"file":"source.go","line":2,"symbol":"Search"}"#,
        )
        .await
        .unwrap();
    assert!(
        answer.contains("a b中.go:2:5") && answer.contains("CallSearch()"),
        "{answer}"
    );
    assert!(
        answer.contains("outside.go:1:1") && !answer.contains("OUTSIDE_SNIPPET"),
        "{answer}"
    );
    registry
        .dispatch(
            &ctx,
            "references",
            r#"{"file":"source.go","line":2,"character":4}"#,
        )
        .await
        .unwrap();
    let events = server.events.lock().unwrap().clone();
    let refs = events
        .iter()
        .filter(|event| event["method"] == "textDocument/references")
        .collect::<Vec<_>>();
    assert_eq!(refs.len(), 2);
    for query in refs {
        assert_eq!(query["params"]["position"], json!({"line":1,"character":3}));
    }
    let opened = events
        .iter()
        .find(|event| event["method"] == "textDocument/didOpen")
        .unwrap();
    assert_eq!(
        opened["params"]["textDocument"]["text"],
        "// test\n😀 Search here\n"
    );
    assert!(manager.shutdown().await.is_empty());
}

#[tokio::test]
async fn empty_results_and_language_server_failures_have_distinct_outcomes() {
    let fixture = Fixture::new();
    fixture.write("input.go", b"Name");
    fixture.write("input.txt", b"Name");
    let ctx = fixture.context();
    let raw = r#"{"file":"input.go","line":1,"symbol":"Name"}"#;
    let (empty_registry, manager) = registry(&fixture.0, Arc::new(Server::default()).launcher());
    assert_eq!(
        empty_registry
            .dispatch(&ctx, "references", raw)
            .await
            .unwrap(),
        "no references to Name"
    );
    assert!(manager.shutdown().await.is_empty());

    let failure: LauncherFn =
        Arc::new(|_, _| Box::pin(async { Err(LspError::Io("fixture startup failure".into())) }));
    let (failure_registry, manager) = registry(&fixture.0, failure);
    for (raw, expected) in [
        (raw, "server_error"),
        (
            r#"{"file":"input.txt","line":1,"symbol":"Name"}"#,
            "unsupported_language",
        ),
    ] {
        let out = failure_registry
            .dispatch(&ctx, "references", raw)
            .await
            .unwrap();
        let fallback: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(fallback["reason"], expected);
        assert_eq!(fallback["fallback"], "grep");
    }
    assert!(manager.shutdown().await.is_empty());
}

#[tokio::test]
async fn timeout_falls_back_and_turn_cancellation_propagates() {
    let fixture = Fixture::new();
    fixture.write("input.go", b"Name");
    let ctx = fixture.context();
    let raw = r#"{"file":"input.go","line":1,"symbol":"Name"}"#;
    let launch_started = Arc::new(tokio::sync::Notify::new());
    let notify = launch_started.clone();
    let wait: LauncherFn = Arc::new(move |_, _| {
        notify.notify_one();
        Box::pin(std::future::pending())
    });
    let manager = Arc::new(Manager::with_launcher(&fixture.0, wait));
    let mut registry = Registry::new();
    registry
        .register(Arc::new(References::with_timeout(
            manager.clone(),
            Duration::from_secs(3),
        )))
        .unwrap();
    let (cancel, signal) = CancelSource::new();
    let cancel_ctx = ExecContext::with_cancel(ctx.policy().clone(), signal);
    let (result, ()) = tokio::join!(registry.dispatch(&cancel_ctx, "references", raw), async {
        launch_started.notified().await;
        cancel.cancel();
    });
    assert!(matches!(result, Err(ToolError::Cancelled(_))));

    let mut registry = Registry::new();
    registry
        .register(Arc::new(References::with_timeout(
            manager.clone(),
            Duration::from_millis(20),
        )))
        .unwrap();
    let out = registry.dispatch(&ctx, "references", raw).await.unwrap();
    let fallback: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(fallback["reason"], "timeout");
    assert_eq!(fallback["fallback"], "grep");
    let _ = manager.shutdown().await;
}

#[tokio::test]
async fn invalid_inputs_cannot_launch_language_server() {
    let fixture = Fixture::new();
    fixture.write("huge.go", &vec![b'a'; 1024 * 1024 + 1]);
    fixture.write("invalid.go", b"\xFF");
    fixture.write("valid.go", "😀 x".as_bytes());
    let server = Arc::new(Server::default());
    let (registry, manager) = registry(&fixture.0, server.clone().launcher());
    let ctx = fixture.context();
    for args in [
        r#"{"file":"huge.go","line":1,"symbol":"a"}"#,
        r#"{"file":"invalid.go","line":1,"symbol":"a"}"#,
        r#"{"file":"valid.go","line":1,"character":2}"#,
        r#"{"file":"valid.go","line":1,"symbol":"a"}"#,
        r#"{"file":"valid.go","line":2,"symbol":"x"}"#,
    ] {
        assert!(
            registry.dispatch(&ctx, "references", args).await.is_err(),
            "{args}"
        );
    }
    assert_eq!(server.calls.load(Ordering::Relaxed), 0);
    assert!(manager.shutdown().await.is_empty());
}

#[tokio::test]
async fn absolute_launcher_and_location_bounds() {
    let fixture = Fixture::new();
    fixture.write("input.go", b"Name");
    let ctx = fixture.context();
    let raw = r#"{"file":"input.go","line":1,"symbol":"Name"}"#;
    for long in [false, true] {
        let locations: Vec<_> = (0..51)
            .map(|i| {
                location(
                    &fixture.0.join(format!(
                        "loc{i:02}-{}.go",
                        "a".repeat(if long { 4096 } else { 0 })
                    )),
                    i,
                    0,
                )
            })
            .collect();
        let server = Arc::new(Server {
            locations,
            ..Server::default()
        });
        let (registry, manager) = registry(&fixture.0, server.launcher());
        let out = registry.dispatch(&ctx, "references", raw).await.unwrap();
        assert!(out.contains("51 reference(s)") && out.contains("more") && out.contains("loc00-"));
        assert!(!out.contains("loc50-"));
        assert_eq!(out.contains("loc49-"), !long);
        assert!(out.len() <= 64 * 1024);
        assert!(manager.shutdown().await.is_empty());
    }
    let (registry, manager) = registry(
        &fixture.0,
        trusted_launcher(vec![PathBuf::from("relative"), PathBuf::new()]),
    );
    let out = registry.dispatch(&ctx, "references", raw).await.unwrap();
    assert!(
        out.contains("gopls not found") && out.contains("grep"),
        "{out}"
    );
    assert!(manager.shutdown().await.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn trusted_launcher_starts_fixed_binary_and_handshakes_in_analysis() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    fixture.write("source.go", b"Name");
    let server = fixture.write(
        "gopls",
        br#"#!/bin/sh
[ "$PATH" = "$(/usr/bin/dirname "$0")" ] || exit 1
cr=$(printf '\r')
while IFS= read -r header; do
    case "$header" in
        [Cc]ontent-[Ll]ength:\ *) length=$(printf '%s' "$header" | /usr/bin/tr -cd '0-9');;
        "$cr")
            request=$(/bin/dd bs=1 count="$length" 2>/dev/null)
            case "$request" in
                *'"method":"initialize"'*) result='{"capabilities":{}}';;
                *'"method":"textDocument/references"'*) result='[]';;
                *'"method":"shutdown"'*) result='null';;
                *'"method":"exit"'*) exit 0;;
                *) continue;;
            esac
            id=$(printf '%s\n' "$request" | /usr/bin/sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
            reply=$(printf '{"jsonrpc":"2.0","id":%s,"result":%s}' "$id" "$result")
            printf 'Content-Length: %s\r\n\r\n%s' "${#reply}" "$reply"
            ;;
    esac
done
"#,
    );
    fs::set_permissions(server, fs::Permissions::from_mode(0o755)).unwrap();
    let (registry, manager) = registry(
        &fixture.0,
        trusted_launcher(vec!["relative".into(), PathBuf::new(), fixture.0.clone()]),
    );
    let ctx = fixture.context();
    ctx.policy().set_workflow(Workflow::PlanAnalyze);
    let response = registry
        .dispatch(
            &ctx,
            "references",
            r#"{"file":"source.go","line":1,"symbol":"Name"}"#,
        )
        .await
        .unwrap();
    assert_eq!(response, "no references to Name");
    assert!(manager.shutdown().await.is_empty());
}
