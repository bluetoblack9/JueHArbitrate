use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::pending;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::sync::{Notify, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout};

use crate::cancel::{CancelSignal, CancelSource};

use super::types::{CallToolResult, InitializeResult, ListToolsResult, PROTOCOL_VERSION, ToolDef};

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub frame_bytes: usize,
    pub queued_requests: usize,
    pub queued_bytes: usize,
    pub pending_requests: usize,
    pub close_grace: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            frame_bytes: 1024 * 1024,
            queued_requests: 32,
            queued_bytes: 2 * 1024 * 1024,
            pending_requests: 64,
            close_grace: Duration::from_millis(250),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub stage: &'static str,
    pub kind: ErrorKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    Cancelled,
    Timeout,
    Closed,
    Backpressure,
    FrameTooLarge,
    Rpc { code: i64, message: String },
    Protocol(String),
    Transport(String),
}

impl Error {
    pub(super) fn new(stage: &'static str, kind: ErrorKind) -> Self {
        Self { stage, kind }
    }

    pub fn is_cancelled(&self) -> bool {
        self.kind == ErrorKind::Cancelled
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MCP {}: ", self.stage)?;
        match &self.kind {
            ErrorKind::Cancelled => f.write_str("cancelled"),
            ErrorKind::Timeout => f.write_str("deadline exceeded"),
            ErrorKind::Closed => f.write_str("connection closed"),
            ErrorKind::Backpressure => f.write_str("request capacity exhausted"),
            ErrorKind::FrameTooLarge => f.write_str("frame exceeds byte limit"),
            ErrorKind::Rpc { code, message } => write!(f, "RPC {code}: {message}"),
            ErrorKind::Protocol(detail) | ErrorKind::Transport(detail) => f.write_str(detail),
        }
    }
}

impl std::error::Error for Error {}

type Reply = oneshot::Sender<Result<Option<Box<RawValue>>, Error>>;

struct Frame {
    token: u64,
    stage: &'static str,
    bytes: Vec<u8>,
    deadline: Instant,
    abandoned: CancelSignal,
    cancel: Option<CancelSignal>,
    notification: Option<Reply>,
}

#[derive(Default)]
struct Requests {
    queue: VecDeque<Frame>,
    queued_bytes: usize,
    pending: HashMap<u64, Reply>,
    slots: usize,
    stopped: Option<Error>,
}

struct State {
    requests: Mutex<Requests>,
    queue_ready: Notify,
    stop_requested: Notify,
    done: watch::Sender<Option<Result<(), Error>>>,
    limits: Limits,
}

impl State {
    fn stop(&self, reason: Error) {
        let mut requests = self.requests.lock().unwrap();
        if requests.stopped.is_none() {
            requests.stopped = Some(reason);
            requests.queue.clear();
            requests.queued_bytes = 0;
            requests.pending.clear();
            self.stop_requested.notify_one();
        }
    }

    fn stopped(&self, stage: &'static str) -> Error {
        self.requests
            .lock()
            .unwrap()
            .stopped
            .clone()
            .unwrap_or_else(|| Error::new(stage, ErrorKind::Closed))
    }

    async fn next_frame(&self) -> Option<Frame> {
        loop {
            {
                let mut requests = self.requests.lock().unwrap();
                if requests.stopped.is_some() {
                    return None;
                }
                if let Some(frame) = requests.queue.pop_front() {
                    requests.queued_bytes -= frame.bytes.len();
                    return Some(frame);
                }
            }
            self.queue_ready.notified().await;
        }
    }
}

struct Owner {
    state: Arc<State>,
    next_id: AtomicU64,
    next_token: AtomicU64,
    pid: Option<u32>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.state.stop(Error::new("close", ErrorKind::Closed));
    }
}

struct Slot<'a> {
    state: &'a State,
    token: u64,
    id: Option<u64>,
    abandon: CancelSource,
    received_reply: bool,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if !self.received_reply {
            self.abandon.cancel();
        }
        let mut requests = self.state.requests.lock().unwrap();
        if let Some(id) = self.id {
            requests.pending.remove(&id);
        }
        if let Some(index) = requests
            .queue
            .iter()
            .position(|frame| frame.token == self.token)
        {
            let frame = requests
                .queue
                .remove(index)
                .expect("queue index came from iterating");
            requests.queued_bytes -= frame.bytes.len();
        }
        requests.slots -= 1;
    }
}

/// Cloneable RPC handle. The last handle dropping requests shutdown. Explicit
/// close requests shutdown for all clones and waits for process reaping.
#[derive(Clone)]
pub struct Client {
    owner: Arc<Owner>,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("pid", &self.pid())
            .finish_non_exhaustive()
    }
}

impl Client {
    pub fn from_streams(
        read: impl AsyncRead + Unpin + Send + 'static,
        write: impl AsyncWrite + Unpin + Send + 'static,
        limits: Limits,
    ) -> Self {
        Self::attach(read, write, None, limits)
    }

    pub(super) fn attach(
        read: impl AsyncRead + Unpin + Send + 'static,
        write: impl AsyncWrite + Unpin + Send + 'static,
        child: Option<Child>,
        limits: Limits,
    ) -> Self {
        let (done, _) = watch::channel(None);
        let state = Arc::new(State {
            requests: Mutex::new(Requests::default()),
            queue_ready: Notify::new(),
            stop_requested: Notify::new(),
            done,
            limits,
        });
        let pid = child.as_ref().and_then(Child::id);
        tokio::spawn(supervise(Arc::clone(&state), read, write, child));
        Self {
            owner: Arc::new(Owner {
                state,
                next_id: AtomicU64::new(1),
                next_token: AtomicU64::new(1),
                pid,
            }),
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.owner.pid
    }

    pub fn request_close(&self) {
        self.owner
            .state
            .stop(Error::new("close", ErrorKind::Closed));
    }

    pub async fn close(&self) -> Result<(), Error> {
        self.request_close();
        self.owner
            .state
            .done
            .subscribe()
            .wait_for(Option::is_some)
            .await
            .expect("close result sender owned by client")
            .as_ref()
            .expect("close result available")
            .clone()
    }

    pub async fn initialize(
        &self,
        deadline: Instant,
        cancel: Option<&CancelSignal>,
    ) -> Result<InitializeResult, Error> {
        let result = self.initialize_inner(deadline, cancel).await;
        if result.is_err() {
            self.request_close();
        }
        result
    }

    async fn initialize_inner(
        &self,
        deadline: Instant,
        cancel: Option<&CancelSignal>,
    ) -> Result<InitializeResult, Error> {
        let initialized: InitializeResult = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "arbitrate", "version": env!("CARGO_PKG_VERSION")},
                }),
                deadline,
                cancel,
            )
            .await?;
        if initialized.protocol_version != PROTOCOL_VERSION {
            return Err(Error::new(
                "initialize",
                ErrorKind::Protocol(format!(
                    "unsupported protocol version {:?}",
                    initialized.protocol_version
                )),
            ));
        }
        self.exchange("notifications/initialized", None, deadline, cancel)
            .await?;
        Ok(initialized)
    }

    pub async fn list_tools(
        &self,
        deadline: Instant,
        cancel: Option<&CancelSignal>,
    ) -> Result<Vec<ToolDef>, Error> {
        let result = self.list_tools_inner(deadline, cancel).await;
        if result.is_err() {
            self.request_close();
        }
        result
    }

    async fn list_tools_inner(
        &self,
        deadline: Instant,
        cancel: Option<&CancelSignal>,
    ) -> Result<Vec<ToolDef>, Error> {
        let listed: ListToolsResult = self
            .request("tools/list", json!({}), deadline, cancel)
            .await?;
        if listed.next_cursor.is_some_and(|cursor| !cursor.is_empty()) {
            return Err(Error::new(
                "tools/list",
                ErrorKind::Protocol("server requires paginated discovery".into()),
            ));
        }
        Ok(listed.tools)
    }

    pub async fn call_tool(
        &self,
        name: &str,
        args: Option<Map<String, Value>>,
        deadline: Instant,
        cancel: Option<&CancelSignal>,
    ) -> Result<CallToolResult, Error> {
        self.request(
            "tools/call",
            json!({"name": name, "arguments": args.unwrap_or_default()}),
            deadline,
            cancel,
        )
        .await
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
        deadline: Instant,
        cancel: Option<&CancelSignal>,
    ) -> Result<T, Error> {
        let result = self
            .exchange(method, Some(params), deadline, cancel)
            .await?
            .expect("requests have a result");
        let decoded = if result.get().starts_with('{') {
            serde_json::from_str(result.get()).map_err(|error| error.to_string())
        } else {
            Err("expected a JSON object".into())
        };
        decoded.map_err(|detail| {
            let error = Error::new(
                method,
                ErrorKind::Protocol(format!("invalid result: {detail}")),
            );
            self.owner.state.stop(error.clone());
            error
        })
    }

    async fn exchange(
        &self,
        method: &'static str,
        params: Option<Value>,
        deadline: Instant,
        cancel: Option<&CancelSignal>,
    ) -> Result<Option<Box<RawValue>>, Error> {
        let fail = |kind| Error::new(method, kind);
        if cancel.is_some_and(CancelSignal::is_cancelled) {
            return Err(fail(ErrorKind::Cancelled));
        }
        if deadline <= Instant::now() {
            return Err(fail(ErrorKind::Timeout));
        }

        let state = &self.owner.state;
        let (tx, rx) = oneshot::channel();
        let (abandon, abandoned) = CancelSource::new();
        let (id, token) = {
            let mut requests = state.requests.lock().unwrap();
            if let Some(error) = &requests.stopped {
                return Err(error.clone());
            }
            if requests.queue.len() >= state.limits.queued_requests
                || requests.slots >= state.limits.pending_requests
            {
                return Err(fail(ErrorKind::Backpressure));
            }
            let id = params
                .as_ref()
                .map(|_| self.owner.next_id.fetch_add(1, Ordering::Relaxed));
            let token = self.owner.next_token.fetch_add(1, Ordering::Relaxed);
            let packet = Outbound {
                jsonrpc: "2.0",
                id,
                method,
                params,
            };
            let limit = state.limits.frame_bytes.min(
                state
                    .limits
                    .queued_bytes
                    .saturating_sub(requests.queued_bytes),
            );
            let mut bytes = FrameBuffer {
                bytes: Vec::new(),
                limit,
            };
            serde_json::to_writer(&mut bytes, &packet)
                .map_err(|_| fail(frame_capacity_kind(state, &requests)))?;
            io::Write::write_all(&mut bytes, b"\n")
                .map_err(|_| fail(frame_capacity_kind(state, &requests)))?;
            if cancel.is_some_and(CancelSignal::is_cancelled) {
                return Err(fail(ErrorKind::Cancelled));
            }
            if deadline <= Instant::now() {
                return Err(fail(ErrorKind::Timeout));
            }
            let mut notification = Some(tx);
            if let Some(id) = id {
                requests
                    .pending
                    .insert(id, notification.take().expect("reply sender initialized"));
            }
            requests.queued_bytes += bytes.bytes.len();
            requests.slots += 1;
            requests.queue.push_back(Frame {
                token,
                stage: method,
                bytes: bytes.bytes,
                deadline,
                abandoned,
                cancel: cancel.cloned(),
                notification,
            });
            (id, token)
        };

        let mut slot = Slot {
            state,
            token,
            id,
            abandon,
            received_reply: false,
        };
        state.queue_ready.notify_one();
        tokio::select! {
            biased;
            () = cancelled(cancel) => Err(fail(ErrorKind::Cancelled)),
            () = sleep_until(deadline) => Err(fail(ErrorKind::Timeout)),
            reply = rx => {
                slot.received_reply = reply.is_ok();
                reply.unwrap_or_else(|_| Err(state.stopped(method)))
            },
        }
    }
}

#[derive(Serialize)]
struct Outbound {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<Value>,
}

struct FrameBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl io::Write for FrameBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("frame exceeds available capacity"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn frame_capacity_kind(state: &State, requests: &Requests) -> ErrorKind {
    if state.limits.frame_bytes
        <= state
            .limits
            .queued_bytes
            .saturating_sub(requests.queued_bytes)
    {
        ErrorKind::FrameTooLarge
    } else {
        ErrorKind::Backpressure
    }
}

async fn cancelled(cancel: Option<&CancelSignal>) {
    match cancel {
        Some(signal) => signal.cancelled().await,
        None => pending().await,
    }
}

async fn supervise(
    state: Arc<State>,
    read: impl AsyncRead + Unpin,
    write: impl AsyncWrite + Unpin,
    mut child: Option<Child>,
) {
    let reason = tokio::select! {
        biased;
        () = state.stop_requested.notified() => state.stopped("close"),
        reason = read_responses(&state, read) => reason,
        reason = write_frames(&state, write) => reason,
        reason = child_exit(child.as_mut()) => reason,
    };
    state.stop(reason);

    // The select drops the readers and writers before waiting on the child.
    // The pipe closing gives cooperative children a chance to exit.
    let result = if let Some(mut child) = child {
        match timeout(state.limits.close_grace, child.wait()).await {
            Ok(result) => result.map(|_| ()),
            Err(_) => child.kill().await,
        }
        .map_err(|error| Error::new("reap server", ErrorKind::Transport(error.to_string())))
    } else {
        Ok(())
    };
    state.done.send_replace(Some(result));
}

async fn child_exit(child: Option<&mut Child>) -> Error {
    let detail = match child {
        Some(child) => match child.wait().await {
            Ok(status) => format!("server exited with {status}"),
            Err(error) => error.to_string(),
        },
        None => pending().await,
    };
    Error::new("wait server", ErrorKind::Transport(detail))
}

async fn write_frames(state: &State, mut writer: impl AsyncWrite + Unpin) -> Error {
    while let Some(frame) = state.next_frame().await {
        if frame.abandoned.is_cancelled()
            || frame
                .cancel
                .as_ref()
                .is_some_and(CancelSignal::is_cancelled)
        {
            continue;
        }
        if frame.deadline <= Instant::now() {
            if let Some(reply) = frame.notification {
                let _ = reply.send(Err(Error::new(frame.stage, ErrorKind::Timeout)));
            }
            continue;
        }
        let mut written = 0;
        let fail = |kind| Error::new(frame.stage, kind);
        let transmission = async {
            while written < frame.bytes.len() {
                let n = writer.write(&frame.bytes[written..]).await?;
                if n == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                written += n;
            }
            writer.flush().await
        };
        let result = tokio::select! {
            biased;
            () = frame.abandoned.cancelled() => Err(fail(ErrorKind::Cancelled)),
            () = cancelled(frame.cancel.as_ref()) => Err(fail(ErrorKind::Cancelled)),
            () = sleep_until(frame.deadline) => Err(fail(ErrorKind::Timeout)),
            result = transmission => result.map_err(|error| Error::new("write frame", ErrorKind::Transport(error.to_string()))),
        };
        if let Err(error) = &result
            && (written != 0 || matches!(error.kind, ErrorKind::Transport(_)))
        {
            // A partial frame makes the next frame's boundary ambiguous.
            return Error::new(
                "write frame",
                ErrorKind::Transport(format!("incomplete {} frame: {error}", frame.stage,)),
            );
        }
        if let Some(reply) = frame.notification {
            let _ = reply.send(result.map(|()| None));
        }
        tokio::task::consume_budget().await;
    }
    state.stopped("write frame")
}

#[derive(Deserialize)]
struct Inbound {
    #[serde(default, deserialize_with = "field_present")]
    method: bool,
    jsonrpc: Option<Box<RawValue>>,
    id: Option<Box<RawValue>>,
    result: Option<Box<RawValue>>,
    error: Option<Box<RawValue>>,
}

fn field_present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(deserializer).map(|_| true)
}

#[derive(Deserialize)]
struct RpcError {
    code: i64,
    message: String,
}

async fn read_responses(state: &State, reader: impl AsyncRead + Unpin) -> Error {
    let mut reader = BufReader::new(reader);
    let mut frame = Vec::new();
    loop {
        let read = read_frame(&mut reader, &mut frame, state.limits.frame_bytes).await;
        if let Err(error) = read {
            return error;
        }

        if frame
            .iter()
            .copied()
            .find(|byte| !byte.is_ascii_whitespace())
            != Some(b'{')
        {
            return Error::new(
                "read frame",
                ErrorKind::Protocol("expected a JSON-RPC object".into()),
            );
        }
        let inbound: Inbound = match serde_json::from_slice(&frame) {
            Ok(inbound) => inbound,
            Err(error) => return Error::new("read frame", ErrorKind::Protocol(error.to_string())),
        };
        if !inbound.method
            && let Some(id) = inbound
                .id
                .and_then(|id| serde_json::from_str::<u64>(id.get()).ok())
        {
            let sender = state.requests.lock().unwrap().pending.remove(&id);
            if let Some(sender) = sender {
                match response(inbound.jsonrpc.as_deref(), inbound.result, inbound.error) {
                    Ok(reply) => {
                        let _ = sender.send(reply);
                    }
                    Err(error) => {
                        let _ = sender.send(Err(error.clone()));
                        return error;
                    }
                }
            }
        }
        frame.clear();
        tokio::task::consume_budget().await;
    }
}

fn response(
    version: Option<&RawValue>,
    result: Option<Box<RawValue>>,
    error: Option<Box<RawValue>>,
) -> Result<Result<Option<Box<RawValue>>, Error>, Error> {
    let malformed = |detail: String| Error::new("read response", ErrorKind::Protocol(detail));
    let version = version.and_then(|value| serde_json::from_str::<String>(value.get()).ok());
    if version.as_deref() != Some("2.0") {
        return Err(malformed("expected JSON-RPC version 2.0".into()));
    }
    match (result, error) {
        (Some(result), None) => Ok(Ok(Some(result))),
        (None, Some(error)) => {
            let RpcError { code, message } = serde_json::from_str(error.get())
                .map_err(|error| malformed(format!("invalid RPC error: {error}")))?;
            Ok(Err(Error::new(
                "read response",
                ErrorKind::Rpc { code, message },
            )))
        }
        _ => Err(malformed("expected either result or error".into())),
    }
}

async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    frame: &mut Vec<u8>,
    limit: usize,
) -> Result<(), Error> {
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|error| Error::new("read frame", ErrorKind::Transport(error.to_string())))?;
        if available.is_empty() {
            return Err(Error::new(
                "read frame",
                ErrorKind::Transport("unexpected EOF".into()),
            ));
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let size = end.map_or(available.len(), |index| index + 1);
        if size > limit - frame.len() {
            return Err(Error::new("read frame", ErrorKind::FrameTooLarge));
        }
        frame.extend_from_slice(&available[..size]);
        reader.consume(size);
        if end.is_some() {
            return Ok(());
        }
    }
}
