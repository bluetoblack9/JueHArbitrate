//! Async JSON-RPC 2.0 LSP client with CAS+RAII bounded outbound queue,
//! per-URI serialization with cancel drain grace, and round-based independent reaper.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::{Duration, Instant};

use arbitrate_core::childenv;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::framing::{frame_bytes, read_message};
use super::types::{CallOptions, Location, LspError, Position, ServerConfig};
use super::{DEFAULT_CANCEL_DRAIN_GRACE, MAX_OUTBOUND_QUEUE_BYTES, MAX_OUTBOUND_QUEUE_MESSAGES};

pub type CustomReaperFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

pub(crate) type DrainTimeoutHook =
    Arc<dyn Fn(Arc<Client>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

pub(crate) type DrainAbortHook = Arc<dyn Fn(Arc<Client>) + Send + Sync>;

pub(crate) struct DrainHooks {
    pub on_timeout: DrainTimeoutHook,
    pub on_abort: DrainAbortHook,
}

enum ChildReaper {
    Subprocess(Box<Child>),
    Custom(CustomReaperFn),
}

struct QueuedFrame {
    bytes: Vec<u8>,
    budget: Arc<AtomicUsize>,
    reserved: usize,
}

impl Drop for QueuedFrame {
    fn drop(&mut self) {
        self.budget.fetch_sub(self.reserved, Ordering::AcqRel);
    }
}

/// Handle returned by [`Client::begin_close`] bound to a specific reap round.
#[derive(Clone)]
pub struct CloseAttempt {
    pub round: u64,
    pub(crate) rx: watch::Receiver<Option<Result<(), String>>>,
    driver: Option<Arc<ReapRoundDriver>>,
}

impl std::fmt::Debug for CloseAttempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloseAttempt")
            .field("round", &self.round)
            .finish()
    }
}

impl CloseAttempt {
    pub fn round(&self) -> u64 {
        self.round
    }

    /// Awaits completion of this specific reap round, starting the reaper on the
    /// current Tokio runtime if the originally scheduled task has not started yet.
    pub async fn wait(&self) -> Result<(), LspError> {
        self.wait_with_options(&CallOptions::default()).await
    }

    /// Awaits completion of this specific reap round bounded by `opts`, starting
    /// the reaper on the current Tokio runtime if it has not started yet.
    pub async fn wait_with_options(&self, opts: &CallOptions) -> Result<(), LspError> {
        if let Some(driver) = &self.driver {
            driver.ensure_running_on_current_runtime();
        }
        wait_attempt_rx(self.rx.clone(), opts).await
    }
}

pub(crate) async fn wait_attempt_rx(
    mut rx: watch::Receiver<Option<Result<(), String>>>,
    opts: &CallOptions,
) -> Result<(), LspError> {
    let deadline = opts.timeout.map(|d| tokio::time::Instant::now() + d);
    loop {
        if let Some(res) = rx.borrow_and_update().clone() {
            return res.map_err(LspError::CloseFailed);
        }
        if let Some(ref c) = opts.cancel
            && c.is_cancelled()
        {
            return Err(LspError::Cancelled);
        }
        tokio::select! {
            changed = rx.changed() => {
                if changed.is_err() {
                    return match rx.borrow().clone() {
                        Some(res) => res.map_err(LspError::CloseFailed),
                        None => Err(LspError::CloseFailed("reaper task dropped without result".into())),
                    };
                }
            }
            _ = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                return Err(LspError::Timeout);
            }
            _ = async {
                match &opts.cancel {
                    Some(c) => c.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                return Err(LspError::Cancelled);
            }
        }
    }
}

enum ReapState {
    Open,
    Closing {
        round: u64,
        rx: watch::Receiver<Option<Result<(), String>>>,
        driver: Arc<ReapRoundDriver>,
    },
    Closed,
    CloseFailed {
        #[allow(dead_code)]
        last_err: String,
    },
}

struct ReapStateHolder {
    next_round: u64,
    state: ReapState,
}

struct PendingGuard {
    inner: Arc<ClientInner>,
    id: i64,
    active: bool,
}

impl PendingGuard {
    fn new(inner: Arc<ClientInner>, id: i64) -> Self {
        Self {
            inner,
            id,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if self.active {
            self.inner
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.id);
        }
    }
}

type PendingRequest = (
    i64,
    oneshot::Receiver<Result<Value, LspError>>,
    PendingGuard,
);

struct ClientInner {
    out_tx: mpsc::Sender<QueuedFrame>,
    queued_bytes: Arc<AtomicUsize>,
    next_id: AtomicI64,
    pending: StdMutex<HashMap<i64, oneshot::Sender<Result<Value, LspError>>>>,
    alive: AtomicBool,
    dead_err: StdMutex<Option<LspError>>,
    closed_tx: watch::Sender<bool>,
    open_docs: StdMutex<HashSet<String>>,
    uri_locks: StdMutex<HashMap<String, Weak<AsyncMutex<()>>>>,
    cancel_drain_grace_ms: AtomicU64,
    child: AsyncMutex<Option<ChildReaper>>,
    reap: StdMutex<ReapStateHolder>,
    tasks: StdMutex<Vec<JoinHandle<()>>>,
    runtime: tokio::runtime::Handle,
}

impl ClientInner {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    fn dead_error(&self) -> LspError {
        self.dead_err
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or(LspError::Closed)
    }

    fn fail(&self, err: LspError) {
        self.alive.store(false, Ordering::Release);
        {
            let mut d = self.dead_err.lock().unwrap_or_else(|e| e.into_inner());
            if d.is_none() {
                *d = Some(err.clone());
            }
        }
        let _ = self.closed_tx.send_replace(true);
        let waiters: Vec<_> = {
            let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, tx)| tx).collect()
        };
        for tx in waiters {
            let _ = tx.send(Err(err.clone()));
        }
    }

    fn enqueue_body(&self, body: &[u8]) -> Result<(), LspError> {
        if !self.is_alive() {
            return Err(self.dead_error());
        }
        let bytes = frame_bytes(body);
        let len = bytes.len();
        let reserved = self
            .queued_bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                cur.checked_add(len)
                    .filter(|&next| next <= MAX_OUTBOUND_QUEUE_BYTES)
            });
        if reserved.is_err() {
            self.fail(LspError::QueueFull);
            return Err(LspError::QueueFull);
        }
        let frame = QueuedFrame {
            bytes,
            budget: Arc::clone(&self.queued_bytes),
            reserved: len,
        };
        match self.out_tx.try_send(frame) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_frame)) => {
                // `_frame` drops here and automatically releases `reserved` bytes!
                self.fail(LspError::QueueFull);
                Err(LspError::QueueFull)
            }
            Err(mpsc::error::TrySendError::Closed(_frame)) => {
                self.fail(LspError::Closed);
                Err(LspError::Closed)
            }
        }
    }

    fn uri_lock(&self, uri: &str) -> Arc<AsyncMutex<()>> {
        let mut map = self.uri_locks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(weak) = map.get(uri)
            && let Some(strong) = weak.upgrade()
        {
            return strong;
        }
        map.retain(|_, w| w.strong_count() > 0);
        let lock = Arc::new(AsyncMutex::new(()));
        map.insert(uri.to_string(), Arc::downgrade(&lock));
        lock
    }
}

/// Minimal async JSON-RPC 2.0 LSP client.
pub struct Client {
    inner: Arc<ClientInner>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("alive", &self.is_alive())
            .finish()
    }
}

impl Client {
    /// Launches a real language server subprocess with sanitized environment (`childenv`).
    pub fn start_server(cfg: &ServerConfig) -> Result<Arc<Self>, LspError> {
        let mut cmd = tokio::process::Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .env_clear();

        for entry in childenv::sanitized(&[]) {
            if let Some((k, v)) = entry.split_once('=') {
                cmd.env(k, v);
            }
        }
        for entry in &cfg.env {
            if let Some((k, v)) = entry.split_once('=') {
                cmd.env(k, v);
            }
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| LspError::Io(format!("start {:?}: {e}", cfg.command)))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| LspError::Io("missing child stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LspError::Io("missing child stdout pipe".into()))?;

        Ok(Self::from_parts(
            stdout,
            stdin,
            Some(ChildReaper::Subprocess(Box::new(child))),
        ))
    }

    /// Wires an existing async `(reader, writer)` pair (used by tests & in-memory transports).
    pub fn from_io<R, W>(reader: R, writer: W) -> Arc<Self>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::from_parts(reader, writer, None)
    }

    /// Wires an existing async `(reader, writer)` pair with a custom async reaper hook.
    pub fn from_io_with_reaper<R, W>(reader: R, writer: W, reaper: CustomReaperFn) -> Arc<Self>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::from_parts(reader, writer, Some(ChildReaper::Custom(reaper)))
    }

    fn from_parts<R, W>(reader: R, mut writer: W, child: Option<ChildReaper>) -> Arc<Self>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let runtime = tokio::runtime::Handle::current();
        let (out_tx, mut out_rx) = mpsc::channel::<QueuedFrame>(MAX_OUTBOUND_QUEUE_MESSAGES);
        let (closed_tx, _) = watch::channel(false);
        let inner = Arc::new(ClientInner {
            out_tx,
            queued_bytes: Arc::new(AtomicUsize::new(0)),
            next_id: AtomicI64::new(1),
            pending: StdMutex::new(HashMap::new()),
            alive: AtomicBool::new(true),
            dead_err: StdMutex::new(None),
            closed_tx,
            open_docs: StdMutex::new(HashSet::new()),
            uri_locks: StdMutex::new(HashMap::new()),
            cancel_drain_grace_ms: AtomicU64::new(DEFAULT_CANCEL_DRAIN_GRACE.as_millis() as u64),
            child: AsyncMutex::new(child),
            reap: StdMutex::new(ReapStateHolder {
                next_round: 0,
                state: ReapState::Open,
            }),
            tasks: StdMutex::new(Vec::new()),
            runtime: runtime.clone(),
        });

        let inner_w = Arc::clone(&inner);
        let writer_handle = runtime.spawn(async move {
            while let Some(frame) = out_rx.recv().await {
                let res = writer.write_all(&frame.bytes).await;
                let flush_res = if res.is_ok() {
                    writer.flush().await
                } else {
                    res
                };
                drop(frame);
                if let Err(err) = flush_res {
                    inner_w.fail(LspError::Io(format!("writer failed: {err}")));
                    break;
                }
            }
        });

        let inner_r = Arc::clone(&inner);
        let reader_handle = runtime.spawn(async move {
            let mut buf_reader = BufReader::new(reader);
            loop {
                match read_message(&mut buf_reader).await {
                    Ok(body) => {
                        let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
                            continue;
                        };
                        let has_method = msg
                            .get("method")
                            .and_then(Value::as_str)
                            .is_some_and(|m| !m.is_empty());
                        let id_val = msg.get("id");
                        match (has_method, id_val) {
                            (true, Some(id)) => {
                                // Server -> client request: answer MethodNotFound via non-blocking try_send.
                                let reply = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": { "code": -32601, "message": "method not handled by arbitrate" }
                                });
                                if let Ok(bytes) = serde_json::to_vec(&reply) {
                                    let _ = inner_r.enqueue_body(&bytes);
                                }
                            }
                            (true, None) => {
                                // Notification -> ignore.
                            }
                            (false, Some(id)) => {
                                if let Some(req_id) = id.as_i64() {
                                    let res = if let Some(err) = msg.get("error") {
                                        let code =
                                            err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                                        let message = err
                                            .get("message")
                                            .and_then(Value::as_str)
                                            .unwrap_or("unknown rpc error")
                                            .to_string();
                                        Err(LspError::Rpc { code, message })
                                    } else {
                                        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
                                    };
                                    let tx = inner_r
                                        .pending
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .remove(&req_id);
                                    if let Some(tx) = tx {
                                        let _ = tx.send(res);
                                    }
                                }
                            }
                            (false, None) => {}
                        }
                    }
                    Err(err) => {
                        inner_r.fail(err);
                        break;
                    }
                }
            }
        });

        inner
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend([writer_handle, reader_handle]);

        Arc::new(Self { inner })
    }

    pub fn set_cancel_drain_grace(&self, grace: Duration) {
        self.inner
            .cancel_drain_grace_ms
            .store(grace.as_millis() as u64, Ordering::Relaxed);
    }

    pub fn is_alive(&self) -> bool {
        self.inner.is_alive()
    }

    /// Sends a JSON-RPC request and awaits its response under `opts`.
    pub async fn call(
        &self,
        method: &str,
        params: Value,
        opts: &CallOptions,
    ) -> Result<Value, LspError> {
        let (id, rx, mut guard) = self.send_request(method, params)?;
        let res = self.await_response(rx, opts).await;
        match res {
            Ok(v) => {
                guard.disarm();
                Ok(v)
            }
            Err(LspError::Cancelled) => {
                let _ = self
                    .notify(
                        "$/cancelRequest",
                        json!({ "id": id }),
                        &CallOptions::default(),
                    )
                    .await;
                Err(LspError::Cancelled)
            }
            Err(LspError::Timeout) => {
                let _ = self
                    .notify(
                        "$/cancelRequest",
                        json!({ "id": id }),
                        &CallOptions::default(),
                    )
                    .await;
                Err(LspError::Timeout)
            }
            Err(err) => Err(err),
        }
    }

    /// Enqueues a best-effort synchronous `$/cancelRequest` notification (no `.await`).
    fn enqueue_cancel_request(&self, id: i64) {
        let obj = json!({
            "jsonrpc": "2.0",
            "method": "$/cancelRequest",
            "params": { "id": id }
        });
        if let Ok(body) = serde_json::to_vec(&obj) {
            let _ = self.inner.enqueue_body(&body);
        }
    }

    /// Sends a JSON-RPC notification without expecting a response.
    pub async fn notify(
        &self,
        method: &str,
        params: Value,
        opts: &CallOptions,
    ) -> Result<(), LspError> {
        if let Some(ref c) = opts.cancel
            && c.is_cancelled()
        {
            return Err(LspError::Cancelled);
        }
        let mut obj = json!({ "jsonrpc": "2.0", "method": method });
        if !params.is_null() {
            obj["params"] = params;
        }
        let body = serde_json::to_vec(&obj)
            .map_err(|e| LspError::Protocol(format!("marshal {method}: {e}")))?;
        self.inner.enqueue_body(&body)
    }

    /// Runs the LSP `initialize` request + `initialized` notification handshake.
    pub async fn initialize(&self, root_uri: &str, opts: &CallOptions) -> Result<(), LspError> {
        let params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "capabilities": {},
            "clientInfo": { "name": "arbitrate", "version": env!("CARGO_PKG_VERSION") }
        });
        self.call("initialize", params, opts).await?;
        self.notify("initialized", json!({}), opts).await?;
        Ok(())
    }

    pub async fn did_open(
        &self,
        uri: &str,
        language_id: &str,
        text: &str,
        opts: &CallOptions,
    ) -> Result<(), LspError> {
        let params = json!({
            "textDocument": {
                "uri": uri,
                "languageId": language_id,
                "version": 1,
                "text": text
            }
        });
        self.notify("textDocument/didOpen", params, opts).await?;
        self.inner
            .open_docs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(uri.to_string());
        Ok(())
    }

    pub async fn did_close(&self, uri: &str, opts: &CallOptions) -> Result<(), LspError> {
        let params = json!({ "textDocument": { "uri": uri } });
        self.notify("textDocument/didClose", params, opts).await?;
        self.inner
            .open_docs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(uri);
        Ok(())
    }

    pub async fn references(
        &self,
        uri: &str,
        pos: Position,
        include_decl: bool,
        opts: &CallOptions,
    ) -> Result<Vec<Location>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": pos,
            "context": { "includeDeclaration": include_decl }
        });
        let raw = self.call("textDocument/references", params, opts).await?;
        decode_locations(raw)
    }

    /// Per-URI serialized `didClose? -> didOpen -> references` with cancel/timeout drain window.
    pub async fn sync_and_references(
        self: &Arc<Self>,
        uri: &str,
        language_id: &str,
        content: &str,
        pos: Position,
        include_decl: bool,
        opts: &CallOptions,
    ) -> Result<Vec<Location>, LspError> {
        self.sync_and_references_with_hook(uri, language_id, content, pos, include_decl, opts, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn sync_and_references_with_hook(
        self: &Arc<Self>,
        uri: &str,
        language_id: &str,
        content: &str,
        pos: Position,
        include_decl: bool,
        opts: &CallOptions,
        drain_hooks: Option<DrainHooks>,
    ) -> Result<Vec<Location>, LspError> {
        let deadline = opts.timeout.map(|d| Instant::now() + d);
        let uri_mutex = self.inner.uri_lock(uri);
        let uri_guard =
            acquire_mutex_with_options(uri_mutex, deadline, opts.cancel.as_ref()).await?;

        // Check liveness BEFORE sending any frame so queued callers know zero frames were sent.
        if !self.is_alive() {
            return Err(LspError::ClosedBeforeSend);
        }

        let rem_opts = CallOptions {
            timeout: remaining_from(deadline),
            cancel: opts.cancel.clone(),
        };

        let was_open = self
            .inner
            .open_docs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(uri);
        if was_open {
            self.did_close(uri, &rem_opts).await?;
        }
        self.did_open(uri, language_id, content, &rem_opts).await?;

        let params = json!({
            "textDocument": { "uri": uri },
            "position": pos,
            "context": { "includeDeclaration": include_decl }
        });
        let (id, rx, pending_guard) = self.send_request("textDocument/references", params)?;

        struct InFlightDrainGuard {
            client: Arc<Client>,
            id: i64,
            rx: Option<oneshot::Receiver<Result<Value, LspError>>>,
            pending_guard: Option<PendingGuard>,
            uri_guard: Option<tokio::sync::OwnedMutexGuard<()>>,
            drain_hooks: Option<DrainHooks>,
            armed: bool,
        }

        impl InFlightDrainGuard {
            fn disarm(&mut self, disarm_pending: bool) {
                self.armed = false;
                if disarm_pending {
                    if let Some(mut pg) = self.pending_guard.take() {
                        pg.disarm();
                    }
                } else {
                    drop(self.pending_guard.take());
                }
                drop(self.rx.take());
                drop(self.uri_guard.take());
            }

            fn spawn_drain(&mut self) {
                if !self.armed {
                    return;
                }
                self.armed = false;
                self.client.enqueue_cancel_request(self.id);

                let client_arc = Arc::clone(&self.client);
                let rx = self.rx.take();
                let pending_guard = self.pending_guard.take();
                let uri_guard = self.uri_guard.take();
                let (on_timeout, on_abort) = match self.drain_hooks.take() {
                    Some(hooks) => (Some(hooks.on_timeout), Some(hooks.on_abort)),
                    None => (None, None),
                };
                let grace = Duration::from_millis(
                    client_arc
                        .inner
                        .cancel_drain_grace_ms
                        .load(Ordering::Relaxed),
                );

                struct DrainTaskGuard {
                    client: Arc<Client>,
                    pending_guard: Option<PendingGuard>,
                    uri_guard: Option<tokio::sync::OwnedMutexGuard<()>>,
                    on_abort: Option<DrainAbortHook>,
                    finished: bool,
                }

                impl Drop for DrainTaskGuard {
                    fn drop(&mut self) {
                        drop(self.pending_guard.take());
                        if !self.finished {
                            // If the drain task is dropped before completing (e.g. runtime
                            // shutdown or task abort), mark the connection un-reusable and
                            // register close (via Manager when managed) BEFORE releasing the
                            // per-URI mutex so queued queries observe `ClosedBeforeSend` and
                            // Manager owns & reports this close round.
                            self.client.inner.fail(LspError::Closed);
                            if let Some(on_abort) = self.on_abort.take() {
                                on_abort(Arc::clone(&self.client));
                            } else {
                                let _ = self.client.begin_close();
                            }
                        }
                        drop(self.uri_guard.take());
                    }
                }

                let mut task_guard = DrainTaskGuard {
                    client: Arc::clone(&client_arc),
                    pending_guard,
                    uri_guard,
                    on_abort,
                    finished: false,
                };

                // Always schedule drain on the client's own saved runtime (never an unrelated
                // caller runtime that might shut down while the client is still alive).
                let handle = client_arc.inner.runtime.clone();
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    handle.spawn(async move {
                        let mut closed_rx = client_arc.inner.closed_tx.subscribe();
                        let drained = match rx {
                            Some(mut rx) => tokio::select! {
                                _ = &mut rx => true,
                                _ = async {
                                    loop {
                                        if *closed_rx.borrow_and_update() {
                                            break;
                                        }
                                        if closed_rx.changed().await.is_err() {
                                            break;
                                        }
                                    }
                                } => true,
                                _ = tokio::time::sleep(grace) => false,
                            },
                            None => true,
                        };
                        drop(task_guard.pending_guard.take());
                        if !drained && client_arc.is_alive() {
                            if let Some(hook) = on_timeout {
                                hook(Arc::clone(&client_arc)).await;
                            } else {
                                let _ = client_arc.begin_close().wait().await;
                            }
                        }
                        task_guard.finished = true;
                        // Release per-URI mutex ONLY AFTER drain succeeds or stale close commits!
                        drop(task_guard);
                    });
                }));
            }
        }

        impl Drop for InFlightDrainGuard {
            fn drop(&mut self) {
                if self.armed {
                    self.spawn_drain();
                }
            }
        }

        let mut drain_guard = InFlightDrainGuard {
            client: Arc::clone(self),
            id,
            rx: Some(rx),
            pending_guard: Some(pending_guard),
            uri_guard: Some(uri_guard),
            drain_hooks,
            armed: true,
        };

        let call_opts = CallOptions {
            timeout: remaining_from(deadline),
            cancel: opts.cancel.clone(),
        };
        let rx_ref = drain_guard.rx.as_mut().expect("in-flight rx present");
        match self.await_response_mut(rx_ref, &call_opts).await {
            Ok(raw) => {
                drain_guard.disarm(true);
                decode_locations(raw)
            }
            Err(err @ (LspError::Cancelled | LspError::Timeout)) => {
                drain_guard.spawn_drain();
                Err(err)
            }
            Err(err @ LspError::Rpc { .. }) => {
                drain_guard.disarm(true);
                Err(err)
            }
            Err(err) => {
                if self.is_alive() {
                    drain_guard.spawn_drain();
                } else {
                    drain_guard.disarm(false);
                }
                Err(err)
            }
        }
    }

    /// Best-effort graceful LSP `shutdown` request + `exit` notification.
    pub async fn shutdown(&self, opts: &CallOptions) {
        if !self.is_alive() {
            return;
        }
        let _ = self.call("shutdown", Value::Null, opts).await;
        let _ = self.notify("exit", Value::Null, opts).await;
    }

    /// Pure synchronous, zero-`.await` entry point initiating or joining the current reap round.
    pub fn begin_close(&self) -> CloseAttempt {
        let mut holder = self.inner.reap.lock().unwrap_or_else(|e| e.into_inner());
        match &holder.state {
            ReapState::Closing { round, rx, driver } => {
                let attempt = CloseAttempt {
                    round: *round,
                    rx: rx.clone(),
                    driver: Some(Arc::clone(driver)),
                };
                let driver = Arc::clone(driver);
                drop(holder);
                driver.ensure_running_on_current_runtime();
                attempt
            }
            ReapState::Closed => {
                let (_tx, rx) = watch::channel(Some(Ok(())));
                CloseAttempt {
                    round: holder.next_round,
                    rx,
                    driver: None,
                }
            }
            ReapState::Open | ReapState::CloseFailed { .. } => {
                self.inner.fail(LspError::Closed);
                holder.next_round = holder.next_round.wrapping_add(1);
                let round = holder.next_round;
                let (tx, rx) = watch::channel(None);
                let settlement_guard = ReaperSettlementGuard {
                    inner: Arc::clone(&self.inner),
                    round,
                    tx,
                    settled: false,
                };
                let driver = ReapRoundDriver::new(Arc::clone(&self.inner), settlement_guard);
                holder.state = ReapState::Closing {
                    round,
                    rx: rx.clone(),
                    driver: Arc::clone(&driver),
                };
                drop(holder);

                let handle = tokio::runtime::Handle::try_current()
                    .unwrap_or_else(|_| self.inner.runtime.clone());
                driver.spawn_on(&handle);

                CloseAttempt {
                    round,
                    rx,
                    driver: Some(driver),
                }
            }
        }
    }

    /// Closes this client and awaits the shared independent reaper task.
    pub async fn close(&self) -> Result<(), LspError> {
        self.begin_close().wait().await
    }

    fn send_request(&self, method: &str, params: Value) -> Result<PendingRequest, LspError> {
        if !self.is_alive() {
            return Err(self.inner.dead_error());
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.inner.pending.lock().unwrap_or_else(|e| e.into_inner());
            if !self.is_alive() {
                return Err(self.inner.dead_error());
            }
            map.insert(id, tx);
        }
        let guard = PendingGuard::new(Arc::clone(&self.inner), id);
        let mut obj = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if !params.is_null() {
            obj["params"] = params;
        }
        let body = serde_json::to_vec(&obj)
            .map_err(|e| LspError::Protocol(format!("marshal {method}: {e}")))?;
        self.inner.enqueue_body(&body)?;
        Ok((id, rx, guard))
    }

    async fn await_response(
        &self,
        rx: oneshot::Receiver<Result<Value, LspError>>,
        opts: &CallOptions,
    ) -> Result<Value, LspError> {
        let mut rx = rx;
        self.await_response_mut(&mut rx, opts).await
    }

    async fn await_response_mut(
        &self,
        rx: &mut oneshot::Receiver<Result<Value, LspError>>,
        opts: &CallOptions,
    ) -> Result<Value, LspError> {
        let deadline = opts.timeout.map(|d| tokio::time::Instant::now() + d);
        if let Some(ref c) = opts.cancel
            && c.is_cancelled()
        {
            return Err(LspError::Cancelled);
        }
        let mut closed_rx = self.inner.closed_tx.subscribe();
        tokio::select! {
            res = rx => {
                match res {
                    Ok(inner) => inner,
                    Err(_) => Err(self.inner.dead_error()),
                }
            }
            _ = async {
                loop {
                    if *closed_rx.borrow_and_update() {
                        break;
                    }
                    if closed_rx.changed().await.is_err() {
                        break;
                    }
                }
            } => {
                Err(self.inner.dead_error())
            }
            _ = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                Err(LspError::Timeout)
            }
            _ = async {
                match &opts.cancel {
                    Some(c) => c.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                Err(LspError::Cancelled)
            }
        }
    }
}

struct ReapRoundDriverState {
    pending_spawns: usize,
    started: bool,
    spawned_runtimes: Vec<tokio::runtime::Id>,
    guard: Option<ReaperSettlementGuard>,
}

/// Coordinates at-most-once execution of a single reap round across runtimes.
///
/// If the initial `begin_close()` spawned onto an undriven runtime (e.g. a
/// `current_thread` runtime only entered via `rt.enter()`), an active waiter on
/// another driven runtime can call [`ReapRoundDriver::ensure_running_on_current_runtime`]
/// to start the same reap round without losing or duplicating the round.
/// If all spawned runner tasks drop before any of them ever runs (e.g. shut-down
/// runtime), the last `SpawnTicket` settles the round to `CloseFailed`.
struct ReapRoundDriver {
    inner: Arc<ClientInner>,
    state: StdMutex<ReapRoundDriverState>,
}

struct SpawnTicket {
    driver: Arc<ReapRoundDriver>,
}

impl Drop for SpawnTicket {
    fn drop(&mut self) {
        let orphan_guard = {
            let mut st = self.driver.state.lock().unwrap_or_else(|e| e.into_inner());
            st.pending_spawns = st.pending_spawns.saturating_sub(1);
            if st.pending_spawns == 0 && !st.started {
                st.started = true;
                st.guard.take()
            } else {
                None
            }
        };
        // Drop outside `ReapRoundDriver::state` lock to preserve strict lock ordering.
        drop(orphan_guard);
    }
}

impl ReapRoundDriver {
    fn new(inner: Arc<ClientInner>, guard: ReaperSettlementGuard) -> Arc<Self> {
        Arc::new(Self {
            inner,
            state: StdMutex::new(ReapRoundDriverState {
                pending_spawns: 0,
                started: false,
                spawned_runtimes: Vec::new(),
                guard: Some(guard),
            }),
        })
    }

    fn try_claim(&self) -> Option<ReaperSettlementGuard> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.started {
            return None;
        }
        st.started = true;
        st.guard.take()
    }

    fn spawn_on(self: &Arc<Self>, handle: &tokio::runtime::Handle) {
        let rt_id = handle.id();
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.started || st.guard.is_none() || st.spawned_runtimes.contains(&rt_id) {
                return;
            }
            st.spawned_runtimes.push(rt_id);
            st.pending_spawns += 1;
        }
        let driver = Arc::clone(self);
        let ticket = SpawnTicket {
            driver: Arc::clone(self),
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            handle.spawn(async move {
                let claim = driver.try_claim();
                drop(ticket);
                if let Some(guard) = claim {
                    run_reaper_task(Arc::clone(&driver.inner), guard).await;
                }
            });
        }));
    }

    fn ensure_running_on_current_runtime(self: &Arc<Self>) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            self.spawn_on(&handle);
        }
    }
}

struct ReaperSettlementGuard {
    inner: Arc<ClientInner>,
    round: u64,
    tx: watch::Sender<Option<Result<(), String>>>,
    settled: bool,
}

impl ReaperSettlementGuard {
    fn settle(&mut self, outcome: Result<(), String>) {
        self.settled = true;
        {
            let mut holder = self.inner.reap.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(holder.state, ReapState::Closing { round, .. } if round == self.round) {
                holder.state = match &outcome {
                    Ok(()) => ReapState::Closed,
                    Err(err) => ReapState::CloseFailed {
                        last_err: err.clone(),
                    },
                };
            }
        }
        let _ = self.tx.send_replace(Some(outcome));
    }
}

impl Drop for ReaperSettlementGuard {
    fn drop(&mut self) {
        if !self.settled {
            self.inner.fail(LspError::Closed);
            let err = "reaper task did not complete (panicked or runtime unavailable)".to_string();
            self.settle(Err(err));
        }
    }
}

async fn run_reaper_task(inner: Arc<ClientInner>, mut settlement_guard: ReaperSettlementGuard) {
    inner.fail(LspError::Closed);
    inner
        .open_docs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();

    let handles: Vec<JoinHandle<()>> = {
        let mut t = inner.tasks.lock().unwrap_or_else(|e| e.into_inner());
        t.drain(..).collect()
    };
    for h in handles {
        h.abort();
    }

    let outcome: Result<(), String> = {
        let mut child_slot = inner.child.lock().await;
        if let Some(reaper) = child_slot.as_mut() {
            let res = match reaper {
                ChildReaper::Subprocess(child) => {
                    child.kill().await.map_err(|e| format!("child.kill: {e}"))
                }
                ChildReaper::Custom(func) => func().await,
            };
            if res.is_ok() {
                // Only release child/reaper ownership once reap is confirmed successful;
                // errors AND panics retain `Some(reaper)` in `child_slot` for retries.
                *child_slot = None;
            }
            res
        } else {
            Ok(())
        }
    };

    settlement_guard.settle(outcome);
}

async fn acquire_mutex_with_options(
    mutex: Arc<AsyncMutex<()>>,
    deadline: Option<Instant>,
    cancel: Option<&crate::cancel::CancelSignal>,
) -> Result<tokio::sync::OwnedMutexGuard<()>, LspError> {
    if let Some(c) = cancel
        && c.is_cancelled()
    {
        return Err(LspError::Cancelled);
    }
    let tokio_deadline = deadline.map(|d| {
        let rem = d.saturating_duration_since(Instant::now());
        tokio::time::Instant::now() + rem
    });
    tokio::select! {
        guard = mutex.lock_owned() => Ok(guard),
        _ = async {
            match tokio_deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending::<()>().await,
            }
        } => Err(LspError::Timeout),
        _ = async {
            match cancel {
                Some(c) => c.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        } => Err(LspError::Cancelled),
    }
}

fn remaining_from(deadline: Option<Instant>) -> Option<Duration> {
    deadline.map(|d| d.saturating_duration_since(Instant::now()))
}

fn decode_locations(raw: Value) -> Result<Vec<Location>, LspError> {
    if raw.is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(raw).map_err(|e| LspError::Protocol(format!("decode references: {e}")))
}
