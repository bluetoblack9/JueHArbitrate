//! Agent Client Protocol (ACP) JSON-RPC 2.0 transport and serial dispatcher.
//!
//! Speaks newline-delimited JSON-RPC 2.0 over an async reader/writer pair.
//! Dispatches 5 ACP methods (`initialize`, `session/new`, `session/prompt`,
//! `session/set_config_option`, `session/cancel`) while enforcing single-session
//! turn coordination and strict lock separation between the synchronous cancel
//! table and the async frame writer.

use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, value::RawValue};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt},
    sync::Mutex as AsyncMutex,
    task::JoinHandle,
};

const CODE_SERVER_ERROR: i32 = -32000;
const CODE_METHOD_NOT_FOUND: i32 = -32601;
const CODE_INVALID_PARAMS: i32 = -32602;

fn is_false(v: &bool) -> bool {
    !*v
}

/// Preserves an explicit JSON `null` identifier as `Some(RawValue("null"))`,
/// while absent `"id"` members deserialize as `None` (JSON-RPC notification).
fn deserialize_present_raw<'de, D>(deserializer: D) -> Result<Option<Box<RawValue>>, D::Error>
where
    D: Deserializer<'de>,
{
    Box::<RawValue>::deserialize(deserializer).map(Some)
}

/// Accepts both missing and explicit JSON `null` as an empty `Vec`, while still
/// rejecting non-array types (strings, numbers, booleans, objects).
fn deserialize_null_default_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<Vec<T>>::deserialize(deserializer).map(Option::unwrap_or_default)
}

#[derive(Debug, Deserialize)]
struct Request {
    #[serde(default)]
    _jsonrpc: String,
    #[serde(default, deserialize_with = "deserialize_present_raw")]
    id: Option<Box<RawValue>>,
    #[serde(default)]
    method: String,
    #[serde(default)]
    params: Option<Box<RawValue>>,
}

#[derive(Debug, Serialize)]
struct RpcErrorPayload<'a> {
    code: i32,
    message: &'a str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeParams {
    #[serde(default, rename = "protocolVersion")]
    pub protocol_version: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeResult {
    #[serde(rename = "protocolVersion")]
    pub protocol_version: i64,
    #[serde(rename = "agentCapabilities")]
    pub agent_capabilities: AgentCapabilities,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapabilities {
    #[serde(default, rename = "loadSession")]
    pub load_session: bool,
    #[serde(default, rename = "promptCapabilities")]
    pub prompt_capabilities: PromptCapabilities,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptCapabilities {
    #[serde(default, skip_serializing_if = "is_false")]
    pub image: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSessionParams {
    #[serde(default)]
    pub cwd: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSessionResult {
    #[serde(rename = "sessionId")]
    pub session_id: String,
    #[serde(rename = "configOptions")]
    pub config_options: Option<Vec<ConfigOption>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "currentValue")]
    pub current_value: String,
    pub options: Vec<ConfigSelectOption>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSelectOption {
    pub value: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetConfigOptionParams {
    #[serde(default, rename = "sessionId")]
    pub session_id: String,
    #[serde(default, rename = "configId")]
    pub config_id: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetConfigOptionResult {
    #[serde(rename = "configOptions")]
    pub config_options: Vec<ConfigOption>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentBlock {
    #[serde(default, rename = "type")]
    pub block_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub data: String,
    #[serde(default, rename = "mimeType", skip_serializing_if = "String::is_empty")]
    pub mime_type: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptParams {
    #[serde(default, rename = "sessionId")]
    pub session_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default_vec")]
    pub prompt: Vec<ContentBlock>,
}

impl PromptParams {
    /// Joins non-empty `type == "text"` content blocks separated by `'\n'`.
    pub fn prompt_text(&self) -> String {
        let mut out = String::new();
        for block in &self.prompt {
            if block.block_type == "text" && !block.text.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&block.text);
            }
        }
        out
    }

    /// Returns `type == "image"` content blocks carrying non-empty base64 data, in order.
    pub fn image_blocks(&self) -> Vec<&ContentBlock> {
        self.prompt
            .iter()
            .filter(|block| block.block_type == "image" && !block.data.is_empty())
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptResult {
    #[serde(rename = "stopReason")]
    pub stop_reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionUpdate {
    #[serde(rename = "sessionId")]
    pub session_id: String,
    pub update: Value,
}

#[derive(Debug, Default, Deserialize)]
struct CancelParams {
    #[serde(default, rename = "sessionId")]
    session_id: String,
}

/// Boxed `Send` future returned by async [`Backend`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

type SharedWriter = Arc<AsyncMutex<Box<dyn AsyncWrite + Unpin + Send>>>;

/// Type-erased, cloneable notification sender sharing the server's serialized
/// frame writer.
#[derive(Clone)]
pub struct UpdateSink {
    writer: SharedWriter,
}

impl UpdateSink {
    /// Sends one `session/update` JSON-RPC 2.0 notification frame.
    pub async fn send(&self, update: SessionUpdate) {
        #[derive(Serialize)]
        struct Notification<'a> {
            jsonrpc: &'static str,
            method: &'static str,
            params: &'a SessionUpdate,
        }
        write_frame(
            &self.writer,
            &Notification {
                jsonrpc: "2.0",
                method: "session/update",
                params: &update,
            },
        )
        .await;
    }
}

/// Agent adapter behind the ACP JSON-RPC 2.0 transport.
pub trait Backend: Send + Sync + 'static {
    fn initialize(&self, params: InitializeParams) -> InitializeResult;

    fn new_session<'a>(
        &'a self,
        params: NewSessionParams,
    ) -> BoxFuture<'a, Result<NewSessionResult, String>>;

    fn prompt<'a>(
        &'a self,
        cancel: CancelSignal,
        params: PromptParams,
        updates: UpdateSink,
    ) -> BoxFuture<'a, Result<PromptResult, String>>;

    fn set_config_option<'a>(
        &'a self,
        params: SetConfigOptionParams,
    ) -> BoxFuture<'a, Result<SetConfigOptionResult, String>>;
}

/// Single-client ACP server over newline-delimited JSON-RPC 2.0.
pub struct Server<R, B> {
    reader: R,
    writer: SharedWriter,
    backend: Arc<B>,
    cancels: Arc<StdMutex<HashMap<String, Arc<CancelSource>>>>,
    active_task: Option<JoinHandle<()>>,
}

impl<R, B> Server<R, B>
where
    R: AsyncBufRead + Unpin,
    B: Backend,
{
    pub fn new<W>(reader: R, writer: W, backend: Arc<B>) -> Self
    where
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            reader,
            writer: Arc::new(AsyncMutex::new(Box::new(writer))),
            backend,
            cancels: Arc::new(StdMutex::new(HashMap::new())),
            active_task: None,
        }
    }

    /// Runs the serial read/dispatch loop until EOF, `cancel`, or a read/decode
    /// error. Cancels and awaits any in-flight prompt task before returning.
    pub async fn serve(mut self, cancel: CancelSignal) -> Result<(), String> {
        let mut line = String::new();
        let outcome = loop {
            line.clear();
            let read = tokio::select! {
                biased;
                () = cancel.cancelled() => break Ok(()),
                res = self.reader.read_line(&mut line) => res,
            };
            match read {
                Ok(0) => break Ok(()),
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let req: Request = match serde_json::from_str(trimmed) {
                        Ok(req) => req,
                        Err(err) => break Err(format!("acp: decode request: {err}")),
                    };
                    self.dispatch(&cancel, req).await;
                }
                Err(err) => break Err(format!("acp: read stdin: {err}")),
            }
        };

        // Cancel all active prompts and join the single-slot prompt task before exiting.
        let pending: Vec<Arc<CancelSource>> = {
            let mut guard = self.cancels.lock().unwrap_or_else(|e| e.into_inner());
            guard.drain().map(|(_, source)| source).collect()
        };
        for source in pending {
            source.cancel();
        }
        if let Some(task) = self.active_task.take() {
            let _ = task.await;
        }
        outcome
    }

    async fn dispatch(&mut self, server_cancel: &CancelSignal, req: Request) {
        match req.method.as_str() {
            "initialize" => {
                let params: InitializeParams = parse_lenient(req.params.as_deref());
                let result = self.backend.initialize(params);
                reply(&self.writer, req.id.as_deref(), &result).await;
            }
            "session/new" => {
                let params: NewSessionParams = parse_lenient(req.params.as_deref());
                if self.has_in_flight_prompt() {
                    reply_err(
                        &self.writer,
                        req.id.as_deref(),
                        CODE_SERVER_ERROR,
                        "session/new rejected: a prompt is in flight",
                    )
                    .await;
                    return;
                }
                match self.backend.new_session(params).await {
                    Ok(res) => reply(&self.writer, req.id.as_deref(), &res).await,
                    Err(err) => {
                        reply_err(&self.writer, req.id.as_deref(), CODE_SERVER_ERROR, &err).await
                    }
                }
            }
            "session/prompt" => {
                let params: PromptParams = match parse_strict(req.params.as_deref()) {
                    Ok(p) => p,
                    Err(err) => {
                        reply_err(
                            &self.writer,
                            req.id.as_deref(),
                            CODE_INVALID_PARAMS,
                            &format!("bad prompt params: {err}"),
                        )
                        .await;
                        return;
                    }
                };

                // Synchronously check busy & register cancel token BEFORE spawning
                // so a subsequent session/set_config_option or session/new cannot race.
                let (prompt_source, prompt_signal) = server_cancel.child();
                let registered = {
                    let mut guard = self.cancels.lock().unwrap_or_else(|e| e.into_inner());
                    if !guard.is_empty() {
                        false
                    } else {
                        guard.insert(params.session_id.clone(), Arc::new(prompt_source));
                        true
                    }
                };
                if !registered {
                    reply_err(
                        &self.writer,
                        req.id.as_deref(),
                        CODE_SERVER_ERROR,
                        "prompt rejected: another prompt is already in flight",
                    )
                    .await;
                    return;
                }

                // Reclaim any prior completed prompt task before storing the new handle.
                if let Some(prev) = self.active_task.take() {
                    let _ = prev.await;
                }

                let backend = Arc::clone(&self.backend);
                let writer = Arc::clone(&self.writer);
                let cancels = Arc::clone(&self.cancels);
                let id = req.id;

                self.active_task = Some(tokio::spawn(async move {
                    let mut slot = CancelSlotGuard::new(cancels, params.session_id.clone());
                    let updates = UpdateSink {
                        writer: Arc::clone(&writer),
                    };
                    let outcome = backend.prompt(prompt_signal.clone(), params, updates).await;
                    // Snapshot cancellation BEFORE releasing the cancel slot — `slot.release()`
                    // explicitly calls `source.cancel()`, which flips derived CancelSignals.
                    let was_cancelled = prompt_signal.is_cancelled();
                    // Deregister BEFORE writing the response so a client that immediately
                    // sends session/set_config_option or session/new sees the idle state.
                    slot.release();
                    match outcome {
                        Ok(res) => reply(&writer, id.as_deref(), &res).await,
                        Err(err) => {
                            if was_cancelled {
                                reply(
                                    &writer,
                                    id.as_deref(),
                                    &PromptResult {
                                        stop_reason: "cancelled".to_owned(),
                                    },
                                )
                                .await;
                            } else {
                                reply_err(&writer, id.as_deref(), CODE_SERVER_ERROR, &err).await;
                            }
                        }
                    }
                }));
            }
            "session/set_config_option" => {
                let params: SetConfigOptionParams = match parse_strict(req.params.as_deref()) {
                    Ok(p) => p,
                    Err(err) => {
                        reply_err(
                            &self.writer,
                            req.id.as_deref(),
                            CODE_INVALID_PARAMS,
                            &format!("bad config option params: {err}"),
                        )
                        .await;
                        return;
                    }
                };
                if self.has_in_flight_prompt() {
                    reply_err(
                        &self.writer,
                        req.id.as_deref(),
                        CODE_SERVER_ERROR,
                        "config change rejected: a prompt is in flight (switch models between turns)",
                    )
                    .await;
                    return;
                }
                match self.backend.set_config_option(params).await {
                    Ok(res) => reply(&self.writer, req.id.as_deref(), &res).await,
                    Err(err) => {
                        reply_err(&self.writer, req.id.as_deref(), CODE_SERVER_ERROR, &err).await
                    }
                }
            }
            "session/cancel" => {
                let params: CancelParams = parse_lenient(req.params.as_deref());
                let target = {
                    let guard = self.cancels.lock().unwrap_or_else(|e| e.into_inner());
                    guard.get(&params.session_id).cloned()
                };
                if let Some(source) = target {
                    source.cancel();
                }
            }
            other => {
                if req.id.is_some() {
                    reply_err(
                        &self.writer,
                        req.id.as_deref(),
                        CODE_METHOD_NOT_FOUND,
                        &format!("method not handled: {other}"),
                    )
                    .await;
                }
            }
        }
    }

    fn has_in_flight_prompt(&self) -> bool {
        !self
            .cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }
}

struct CancelSlotGuard {
    cancels: Arc<StdMutex<HashMap<String, Arc<CancelSource>>>>,
    session_id: String,
    armed: bool,
}

impl CancelSlotGuard {
    fn new(cancels: Arc<StdMutex<HashMap<String, Arc<CancelSource>>>>, session_id: String) -> Self {
        Self {
            cancels,
            session_id,
            armed: true,
        }
    }

    fn release(&mut self) {
        if self.armed {
            self.armed = false;
            let removed = {
                let mut guard = self.cancels.lock().unwrap_or_else(|e| e.into_inner());
                guard.remove(&self.session_id)
            };
            if let Some(source) = removed {
                source.cancel();
            }
        }
    }
}

impl Drop for CancelSlotGuard {
    fn drop(&mut self) {
        self.release();
    }
}

fn parse_lenient<T>(raw: Option<&RawValue>) -> T
where
    T: Default + for<'de> Deserialize<'de>,
{
    match raw {
        Some(raw) => serde_json::from_str(raw.get()).unwrap_or_default(),
        None => T::default(),
    }
}

fn parse_strict<T>(raw: Option<&RawValue>) -> Result<T, String>
where
    T: for<'de> Deserialize<'de>,
{
    let raw = raw.ok_or_else(|| "missing params".to_owned())?;
    serde_json::from_str(raw.get()).map_err(|err| err.to_string())
}

async fn write_frame<T: Serialize>(writer: &SharedWriter, payload: &T) {
    let Ok(mut bytes) = serde_json::to_vec(payload) else {
        return;
    };
    bytes.push(b'\n');
    let mut guard = writer.lock().await;
    let _ = guard.write_all(&bytes).await;
    let _ = guard.flush().await;
}

async fn reply<T: Serialize>(writer: &SharedWriter, id: Option<&RawValue>, result: &T) {
    let Some(id) = id else {
        return;
    };
    #[derive(Serialize)]
    struct OkReply<'a, T: Serialize> {
        jsonrpc: &'static str,
        id: &'a RawValue,
        result: &'a T,
    }
    write_frame(
        writer,
        &OkReply {
            jsonrpc: "2.0",
            id,
            result,
        },
    )
    .await;
}

async fn reply_err(writer: &SharedWriter, id: Option<&RawValue>, code: i32, message: &str) {
    let Some(id) = id else {
        return;
    };
    #[derive(Serialize)]
    struct ErrReply<'a> {
        jsonrpc: &'static str,
        id: &'a RawValue,
        error: RpcErrorPayload<'a>,
    }
    write_frame(
        writer,
        &ErrReply {
            jsonrpc: "2.0",
            id,
            error: RpcErrorPayload { code, message },
        },
    )
    .await;
}
