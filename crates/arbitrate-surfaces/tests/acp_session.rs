use arbitrate_core::paths::{canonical_project_root, project_id};
use arbitrate_surfaces::acp::{
    server::{
        Backend, BoxFuture, InitializeParams, InitializeResult, NewSessionParams, NewSessionResult,
        PromptParams, PromptResult, Server, SetConfigOptionParams, SetConfigOptionResult,
        UpdateSink,
    },
    session::{Anchor, Reanchorer, anchor_session},
};
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource, ExecContext},
    fsobserve::Store as ObserveStore,
    permission::{Policy, Preference},
    registry::Tool,
    tools::read::ReadFile,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

static CWD_LOCK: Mutex<()> = Mutex::new(());

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-acp-session-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Restores process cwd on drop. Declare AFTER `TempDir` so LIFO drop restores
/// cwd before `remove_dir_all` (avoids `EBUSY` on Windows).
struct CwdGuard(PathBuf);

impl CwdGuard {
    fn capture() -> Self {
        Self(std::env::current_dir().expect("current_dir"))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

struct AnchorBackend {
    policy: Arc<Policy>,
    anchor: Mutex<Option<Anchor>>,
}

impl Backend for AnchorBackend {
    fn initialize(&self, params: InitializeParams) -> InitializeResult {
        InitializeResult {
            protocol_version: params.protocol_version,
            ..Default::default()
        }
    }

    fn new_session<'a>(
        &'a self,
        params: NewSessionParams,
    ) -> BoxFuture<'a, Result<NewSessionResult, String>> {
        Box::pin(async move {
            let anchor = anchor_session(&params.cwd, Some(self.policy.as_ref()))?;
            let session_id = anchor.name.clone();
            *self.anchor.lock().unwrap() = Some(anchor);
            Ok(NewSessionResult {
                session_id,
                config_options: None,
            })
        })
    }

    fn prompt<'a>(
        &'a self,
        _cancel: CancelSignal,
        _params: PromptParams,
        _updates: UpdateSink,
    ) -> BoxFuture<'a, Result<PromptResult, String>> {
        Box::pin(async {
            Ok(PromptResult {
                stop_reason: "end_turn".to_owned(),
            })
        })
    }

    fn set_config_option<'a>(
        &'a self,
        _params: SetConfigOptionParams,
    ) -> BoxFuture<'a, Result<SetConfigOptionResult, String>> {
        Box::pin(async { Err("no config options on this backend".to_owned()) })
    }
}

async fn send_json(w: &mut tokio::io::DuplexStream, value: &Value) {
    let mut bytes = serde_json::to_vec(value).unwrap();
    bytes.push(b'\n');
    w.write_all(&bytes).await.unwrap();
    w.flush().await.unwrap();
}

async fn read_json(r: &mut BufReader<tokio::io::DuplexStream>) -> Value {
    let mut line = String::new();
    let n = r.read_line(&mut line).await.unwrap();
    assert!(n > 0, "unexpected EOF reading ACP response");
    serde_json::from_str(line.trim()).unwrap()
}

#[tokio::test]
async fn anchor_session_new_session_cwd_effective_for_policy_process_and_read_tool() {
    let _cwd_lock = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = TempDir::new("effective");
    let cwd_guard = CwdGuard::capture();

    let session_dir = canonical_project_root(dir.path()).unwrap();
    let old_cwd = canonical_project_root(cwd_guard.path()).unwrap();
    const FNAME: &str = "d1-probe.txt";
    const BODY: &str = "session-cwd-probe";
    std::fs::write(session_dir.join(FNAME), BODY).unwrap();

    let policy = Arc::new(Policy::new(&old_cwd, Preference::Deny).unwrap());
    let read_tool = ReadFile::new(Arc::new(ObserveStore::new()), 200, 64 * 1024);

    // Before handshake: relative read misses (file exists only in session_dir).
    let ctx_before = ExecContext::new(Arc::clone(&policy));
    assert!(
        read_tool
            .execute(&ctx_before, &format!(r#"{{"path":"{FNAME}"}}"#))
            .await
            .is_err(),
        "relative read must miss before session/new anchors cwd"
    );

    let backend = Arc::new(AnchorBackend {
        policy: Arc::clone(&policy),
        anchor: Mutex::new(None),
    });
    let (mut client_w, server_r) = tokio::io::duplex(64 * 1024);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let mut client_r = BufReader::new(client_r);
    let (cancel_src, cancel_sig) = CancelSource::new();
    let srv = Server::new(BufReader::new(server_r), server_w, Arc::clone(&backend));
    let task = tokio::spawn(async move { srv.serve(cancel_sig).await });

    send_json(
        &mut client_w,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}}),
    )
    .await;
    let init_msg = read_json(&mut client_r).await;
    assert_eq!(init_msg["result"]["protocolVersion"], 1);

    // Pass raw `dir.path()` (may include macOS `/var` symlink) to confirm canonicalization.
    send_json(
        &mut client_w,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": dir.path().to_string_lossy()}}),
    )
    .await;
    let new_msg = read_json(&mut client_r).await;
    assert!(
        new_msg.get("error").is_none(),
        "unexpected error: {new_msg}"
    );

    let want_name = session_dir.file_name().unwrap().to_string_lossy();
    assert_eq!(new_msg["result"]["sessionId"], want_name.as_ref());

    let recorded = backend.anchor.lock().unwrap().clone().unwrap();
    assert_eq!(recorded.abs, session_dir);
    assert_eq!(recorded.project_id, project_id(&session_dir));
    assert_eq!(policy.cwd(), session_dir);
    assert_eq!(
        canonical_project_root(&std::env::current_dir().unwrap()).unwrap(),
        session_dir
    );

    // After handshake: relative read resolves into the anchored session dir.
    let ctx_after = ExecContext::new(Arc::clone(&policy));
    let out = read_tool
        .execute(&ctx_after, &format!(r#"{{"path":"{FNAME}"}}"#))
        .await
        .expect("relative read after session/new");
    assert!(out.contains(BODY), "unexpected read output: {out}");

    drop(client_w);
    cancel_src.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn anchor_session_default_cwd_keeps_current_directory() {
    let _cwd_lock = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cwd_guard = CwdGuard::capture();
    let old_cwd = canonical_project_root(cwd_guard.path()).unwrap();

    let policy = Arc::new(Policy::new(&old_cwd, Preference::Deny).unwrap());
    let backend = Arc::new(AnchorBackend {
        policy: Arc::clone(&policy),
        anchor: Mutex::new(None),
    });

    let (mut client_w, server_r) = tokio::io::duplex(64 * 1024);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let mut client_r = BufReader::new(client_r);
    let (_cancel_src, cancel_sig) = CancelSource::new();
    let srv = Server::new(BufReader::new(server_r), server_w, backend);
    let task = tokio::spawn(async move { srv.serve(cancel_sig).await });

    send_json(
        &mut client_w,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {}}),
    )
    .await;
    let msg = read_json(&mut client_r).await;
    assert!(msg.get("error").is_none(), "unexpected error: {msg}");
    let want_name = old_cwd
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| old_cwd.display().to_string());
    assert_eq!(msg["result"]["sessionId"], want_name);
    assert_eq!(policy.cwd(), old_cwd);

    drop(client_w);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn anchor_session_bad_cwd_and_file_path_fail_loud() {
    let _cwd_lock = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = TempDir::new("bad");
    let _cwd_guard = CwdGuard::capture();

    let policy = Arc::new(Policy::new(dir.path(), Preference::Deny).unwrap());
    let backend = Arc::new(AnchorBackend {
        policy,
        anchor: Mutex::new(None),
    });

    let (mut client_w, server_r) = tokio::io::duplex(64 * 1024);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let mut client_r = BufReader::new(client_r);
    let (_cancel_src, cancel_sig) = CancelSource::new();
    let srv = Server::new(BufReader::new(server_r), server_w, backend);
    let task = tokio::spawn(async move { srv.serve(cancel_sig).await });

    let missing = dir.path().join("no-such-dir");
    send_json(
        &mut client_w,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": missing.to_string_lossy()}}),
    )
    .await;
    let msg = read_json(&mut client_r).await;
    assert_eq!(msg["error"]["code"], -32000);
    assert!(
        msg["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no-such-dir"),
        "error should name bad cwd: {msg}"
    );

    let file_path = dir.path().join("plain-file.txt");
    std::fs::write(&file_path, "not a dir").unwrap();
    send_json(
        &mut client_w,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": file_path.to_string_lossy()}}),
    )
    .await;
    let msg2 = read_json(&mut client_r).await;
    assert_eq!(msg2["error"]["code"], -32000);
    assert!(
        msg2["error"]["message"]
            .as_str()
            .unwrap()
            .contains("plain-file.txt"),
        "error should name non-dir path: {msg2}"
    );

    drop(client_w);
    task.await.unwrap().unwrap();
}

#[test]
fn anchor_session_rolls_back_process_cwd_when_reanchorer_fails() {
    struct FailingReanchorer;
    impl Reanchorer for FailingReanchorer {
        fn reanchor(&self, _cwd: &Path) -> Result<(), String> {
            Err("simulated reanchor failure".to_owned())
        }
    }

    let _cwd_lock = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = TempDir::new("rollback");
    let cwd_guard = CwdGuard::capture();
    let before = canonical_project_root(cwd_guard.path()).unwrap();

    let err = anchor_session(
        &dir.path().to_string_lossy(),
        Some(&FailingReanchorer as &dyn Reanchorer),
    )
    .expect_err("reanchorer failure must fail anchor_session");
    assert!(err.contains("simulated reanchor failure"), "{err}");

    let after = canonical_project_root(&std::env::current_dir().unwrap()).unwrap();
    assert_eq!(
        after, before,
        "process cwd must roll back on reanchor error"
    );
}

#[test]
fn anchor_session_resolves_relative_cwd_against_current_dir() {
    let _cwd_lock = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = TempDir::new("rel");
    let sub = dir.path().join("nested-child");
    std::fs::create_dir_all(&sub).unwrap();
    let want_sub = canonical_project_root(&sub).unwrap();
    let _cwd_guard = CwdGuard::capture();

    std::env::set_current_dir(dir.path()).unwrap();
    let policy = Policy::new(dir.path(), Preference::Deny).unwrap();
    let anchor = anchor_session("./nested-child", Some(&policy as &dyn Reanchorer)).unwrap();
    assert_eq!(anchor.abs, want_sub);
    assert_eq!(anchor.name, "nested-child");
    assert_eq!(anchor.project_id, project_id(&want_sub));
    assert_eq!(policy.cwd(), want_sub);
    assert_eq!(
        canonical_project_root(&std::env::current_dir().unwrap()).unwrap(),
        want_sub
    );
}
