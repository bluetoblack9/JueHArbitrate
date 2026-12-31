//! Subprocess executor for `arbitrate -p --json --no-cron-tick`: per-conversation
//! serialization, global concurrency cap, live single-task JSONL streaming, single
//! self-heal retry, and cross-platform process-tree cleanup via `arbitrate_tools::bgjob`.

use crate::controlplane::frontend::RunEvent;
use arbitrate_tools::bgjob::{POST_KILL_PIPE_DRAIN_GRACE, ProcessTree, SpawnSpec};
use arbitrate_tools::cancel::CancelSignal;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

/// Default global concurrency cap (matches upstream `executor.go:34`).
pub const DEFAULT_EXEC_MAX_PARALLEL: usize = 4;
/// Default per-attempt subprocess timeout (10 minutes).
pub const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Default grace window for process-tree termination & reap.
pub const EXEC_KILL_WAIT_GRACE: Duration = Duration::from_secs(5);

const STDERR_TAIL_CAP: usize = 64 * 1024;
const ERR_DETAIL_TAIL_BYTES: usize = 400;

/// One inbound prompt to execute through `arbitrate` inside a bound project directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecRequest {
    pub conv: String,
    pub dir: PathBuf,
    pub session_id: String,
    pub message: String,
    pub yolo: bool,
}

/// Aggregated outcome of one executed message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecResult {
    pub reply: String,
    pub session_id: String,
    pub attempts: usize,
    pub context_reset: bool,
}

/// Configuration for [`Executor`]. Zero/empty fields fall back to module defaults.
#[derive(Debug, Clone, Default)]
pub struct ExecutorConfig {
    pub binary: PathBuf,
    pub timeout: Duration,
    pub max_parallel: usize,
    pub kill_grace: Duration,
    pub env: Vec<(String, String)>,
}

/// Errors produced by [`Executor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutorError {
    InvalidRequest(String),
    Cancelled,
    Timeout(Duration),
    Spawn {
        binary: PathBuf,
        detail: String,
    },
    Incomplete {
        exit_desc: String,
        lines: usize,
        detail: String,
    },
    Failed {
        exit_desc: String,
        detail: String,
    },
}

impl fmt::Display for ExecutorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(msg) => write!(f, "controlplane: exec: {msg}"),
            Self::Cancelled => f.write_str("controlplane: arbitrate run cancelled"),
            Self::Timeout(d) => write!(f, "controlplane: arbitrate run timed out after {d:?}"),
            Self::Spawn { binary, detail } => {
                write!(f, "controlplane: exec {}: {detail}", binary.display())
            }
            Self::Incomplete {
                exit_desc,
                lines,
                detail,
            } => write!(
                f,
                "controlplane: arbitrate run incomplete (exit={exit_desc:?}, lines={lines}): {detail}"
            ),
            Self::Failed { exit_desc, detail } => {
                write!(
                    f,
                    "controlplane: arbitrate run failed (exit={exit_desc:?}): {detail}"
                )
            }
        }
    }
}

impl std::error::Error for ExecutorError {}

struct ConvEntry {
    sem: Arc<Semaphore>,
    waiters: usize,
}

struct ConvWaitGuard {
    convs: Arc<Mutex<HashMap<String, ConvEntry>>>,
    conv: String,
    sem: Arc<Semaphore>,
}

impl Drop for ConvWaitGuard {
    fn drop(&mut self) {
        let mut map = self.convs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(&self.conv)
            && Arc::ptr_eq(&entry.sem, &self.sem)
        {
            entry.waiters = entry.waiters.saturating_sub(1);
            if entry.waiters == 0 {
                map.remove(&self.conv);
            }
        }
    }
}

/// Drops `_permit` BEFORE `_wait_guard` (declaration order) so the semaphore slot is
/// released before `waiters` decrements under the map mutex.
struct ConvGuard {
    _permit: OwnedSemaphorePermit,
    _wait_guard: ConvWaitGuard,
}

/// Concurrent subprocess executor: serial per conversation, globally capped, self-healing.
pub struct Executor {
    cfg: ExecutorConfig,
    sem: Arc<Semaphore>,
    convs: Arc<Mutex<HashMap<String, ConvEntry>>>,
}

impl Executor {
    /// Builds an [`Executor`] filling zero/empty config fields with authoritative defaults.
    pub fn new(mut cfg: ExecutorConfig) -> Self {
        if cfg.binary.as_os_str().is_empty() {
            cfg.binary = PathBuf::from("arbitrate");
        }
        if cfg.timeout.is_zero() {
            cfg.timeout = DEFAULT_EXEC_TIMEOUT;
        }
        if cfg.max_parallel == 0 {
            cfg.max_parallel = DEFAULT_EXEC_MAX_PARALLEL;
        }
        if cfg.kill_grace.is_zero() {
            cfg.kill_grace = EXEC_KILL_WAIT_GRACE;
        }
        let sem = Arc::new(Semaphore::new(cfg.max_parallel));
        Self {
            cfg,
            sem,
            convs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns the effective global concurrency cap after defaulting.
    pub fn max_parallel(&self) -> usize {
        self.cfg.max_parallel
    }

    /// Executes `req` without a streaming observer (strictly equivalent to `run_stream(None)`).
    pub async fn run(
        &self,
        cancel: CancelSignal,
        req: ExecRequest,
    ) -> Result<ExecResult, ExecutorError> {
        self.run_stream::<fn(RunEvent)>(cancel, req, None).await
    }

    /// Executes `req`, invoking optional synchronous `emit` with a value copy of each parsed
    /// [`RunEvent`] as soon as its JSONL line lands on stdout.
    pub async fn run_stream<F>(
        &self,
        cancel: CancelSignal,
        req: ExecRequest,
        mut emit: Option<F>,
    ) -> Result<ExecResult, ExecutorError>
    where
        F: FnMut(RunEvent) + Send,
    {
        self.validate_request(&req)?;
        let _conv_guard = self.acquire_conv(&cancel, &req.conv).await?;
        let _global_permit = self.acquire_global(&cancel).await?;
        self.run_acquired(&cancel, &req, emit.as_mut()).await
    }

    /// Executes `req` while asynchronously forwarding each [`RunEvent`] in strict FIFO order
    /// via `on_event`. Holds both the per-conversation guard and global permit until every
    /// emitted event has finished draining, preventing cross-run stream interleaving.
    pub async fn run_stream_with<F, Fut>(
        &self,
        cancel: CancelSignal,
        req: ExecRequest,
        mut on_event: F,
    ) -> Result<ExecResult, ExecutorError>
    where
        F: FnMut(RunEvent) -> Fut + Send,
        Fut: Future<Output = ()> + Send,
    {
        self.validate_request(&req)?;
        let _conv_guard = self.acquire_conv(&cancel, &req.conv).await?;
        let _global_permit = self.acquire_global(&cancel).await?;

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<RunEvent>();
        let attempt_loop = async {
            let mut forward = move |ev: RunEvent| {
                let _ = ev_tx.send(ev);
            };
            self.run_acquired(&cancel, &req, Some(&mut forward)).await
        };
        let drain_fut = async {
            while let Some(ev) = ev_rx.recv().await {
                on_event(ev).await;
            }
        };
        let (res, ()) = tokio::join!(attempt_loop, drain_fut);
        res
    }

    fn validate_request(&self, req: &ExecRequest) -> Result<(), ExecutorError> {
        if req.conv.is_empty() {
            return Err(ExecutorError::InvalidRequest("empty Conv".into()));
        }
        if req.dir.as_os_str().is_empty() {
            return Err(ExecutorError::InvalidRequest("empty Dir".into()));
        }
        if req.message.trim().is_empty() {
            return Err(ExecutorError::InvalidRequest("empty Message".into()));
        }
        if has_nul_os(self.cfg.binary.as_os_str())
            || has_nul_os(req.dir.as_os_str())
            || req.message.contains('\0')
            || req.session_id.contains('\0')
        {
            return Err(ExecutorError::InvalidRequest(
                "request or binary contains embedded NUL byte".into(),
            ));
        }
        for (k, v) in &self.cfg.env {
            if k.is_empty() || k.contains('=') || k.contains('\0') || v.contains('\0') {
                return Err(ExecutorError::InvalidRequest(format!(
                    "invalid environment override key {k:?}"
                )));
            }
        }
        Ok(())
    }

    async fn acquire_conv(
        &self,
        cancel: &CancelSignal,
        conv: &str,
    ) -> Result<ConvGuard, ExecutorError> {
        let sem = {
            let mut map = self.convs.lock().unwrap_or_else(|e| e.into_inner());
            let entry = map.entry(conv.to_owned()).or_insert_with(|| ConvEntry {
                sem: Arc::new(Semaphore::new(1)),
                waiters: 0,
            });
            entry.waiters += 1;
            Arc::clone(&entry.sem)
        };
        let wait_guard = ConvWaitGuard {
            convs: Arc::clone(&self.convs),
            conv: conv.to_owned(),
            sem: Arc::clone(&sem),
        };
        let permit = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ExecutorError::Cancelled),
            res = sem.acquire_owned() => res.map_err(|_| ExecutorError::Cancelled)?,
        };
        Ok(ConvGuard {
            _permit: permit,
            _wait_guard: wait_guard,
        })
    }

    async fn acquire_global(
        &self,
        cancel: &CancelSignal,
    ) -> Result<OwnedSemaphorePermit, ExecutorError> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(ExecutorError::Cancelled),
            res = Arc::clone(&self.sem).acquire_owned() => res.map_err(|_| ExecutorError::Cancelled),
        }
    }

    async fn run_acquired<F>(
        &self,
        cancel: &CancelSignal,
        req: &ExecRequest,
        mut emit: Option<&mut F>,
    ) -> Result<ExecResult, ExecutorError>
    where
        F: FnMut(RunEvent) + Send,
    {
        // Box each `attempt` future on the heap so debug builds on Windows's 1 MiB
        // thread stack do not stack-allocate two full copies of `attempt` (plus pipe buffers).
        let first =
            Box::pin(self.attempt(cancel, req, !req.session_id.is_empty(), emit.as_deref_mut()))
                .await;
        match first {
            AttemptResult::Success { reply, session_id } => Ok(ExecResult {
                reply,
                session_id,
                attempts: 1,
                context_reset: false,
            }),
            AttemptResult::Fatal(err) => Err(err),
            AttemptResult::Retryable(_) => {
                // Single self-heal rerun as a first turn (drop `-resume`).
                let context_reset = !req.session_id.is_empty();
                match Box::pin(self.attempt(cancel, req, false, emit)).await {
                    AttemptResult::Success { reply, session_id } => Ok(ExecResult {
                        reply,
                        session_id,
                        attempts: 2,
                        context_reset,
                    }),
                    AttemptResult::Fatal(err) | AttemptResult::Retryable(err) => Err(err),
                }
            }
        }
    }

    async fn attempt<F>(
        &self,
        cancel: &CancelSignal,
        req: &ExecRequest,
        resume: bool,
        mut emit: Option<&mut F>,
    ) -> AttemptResult
    where
        F: FnMut(RunEvent) + Send,
    {
        if cancel.is_cancelled() {
            return AttemptResult::Fatal(ExecutorError::Cancelled);
        }

        let mut args = vec![
            "-p".to_owned(),
            req.message.clone(),
            "--json".to_owned(),
            "--no-cron-tick".to_owned(),
        ];
        if resume && !req.session_id.is_empty() {
            args.push("-resume".to_owned());
            args.push(req.session_id.clone());
        }
        if req.yolo {
            args.push("--yolo".to_owned());
        }

        let spec = SpawnSpec {
            program: self.cfg.binary.clone(),
            args,
            cwd: Some(req.dir.clone()),
            env: None,
        };
        let mut tree = match ProcessTree::spawn_with_overrides(&spec, &self.cfg.env) {
            Ok(tree) => tree,
            Err(err) => {
                if let Some(mut uncleaned) = err.uncleaned {
                    let _ = tokio::time::timeout(
                        self.cfg.kill_grace,
                        uncleaned.terminate_and_verify_reap(),
                    )
                    .await;
                }
                return AttemptResult::Fatal(ExecutorError::Spawn {
                    binary: self.cfg.binary.clone(),
                    detail: err.message,
                });
            }
        };

        let stdout_pipe = tree.take_stdout();
        let stderr_pipe = tree.take_stderr();

        let mut line_acc = LineAccumulator::default();
        let mut outcome = SeekOutcome::default();
        let mut stderr_buf = TailBuf::new(STDERR_TAIL_CAP);

        let run_status = {
            let stdout_fut = async {
                if let Some(pipe) = stdout_pipe {
                    let res = pipe
                        .consume(|chunk| {
                            line_acc.push_chunk(chunk, &mut outcome, &mut emit);
                        })
                        .await;
                    if let Err(err) = res {
                        eprintln!("controlplane: executor: stdout read error: {err}");
                    }
                }
            };
            let stderr_fut = async {
                if let Some(pipe) = stderr_pipe {
                    let res = pipe
                        .consume(|chunk| {
                            stderr_buf.push(chunk);
                        })
                        .await;
                    if let Err(err) = res {
                        eprintln!("controlplane: executor: stderr read error: {err}");
                    }
                }
            };

            let mut drain = pin!(async {
                tokio::join!(stdout_fut, stderr_fut);
            });
            let mut drained = false;
            let mut deadline = pin!(tokio::time::sleep(self.cfg.timeout));

            let status = tokio::select! {
                biased;
                () = cancel.cancelled() => RunStatus::Cancelled,
                () = &mut deadline => RunStatus::TimedOut,
                res = async {
                    let mut leader = pin!(tree.wait_leader_exit());
                    let wait_res = tokio::select! {
                        r = &mut leader => r,
                        () = &mut drain => {
                            drained = true;
                            leader.await
                        }
                    };
                    if !drained
                        && tokio::time::timeout(POST_KILL_PIPE_DRAIN_GRACE, &mut drain)
                            .await
                            .is_ok()
                    {
                        drained = true;
                    }
                    RunStatus::Exited(wait_res)
                } => res,
            };

            // Always reap the leader and terminate any lingering grandchildren.
            let _ =
                tokio::time::timeout(self.cfg.kill_grace, tree.terminate_and_verify_reap()).await;

            if matches!(status, RunStatus::Exited(_)) && !drained {
                let _ = tokio::time::timeout(POST_KILL_PIPE_DRAIN_GRACE, &mut drain).await;
            }
            status
        };

        match run_status {
            RunStatus::Cancelled => AttemptResult::Fatal(ExecutorError::Cancelled),
            RunStatus::TimedOut => {
                if cancel.is_cancelled() {
                    AttemptResult::Fatal(ExecutorError::Cancelled)
                } else {
                    AttemptResult::Fatal(ExecutorError::Timeout(self.cfg.timeout))
                }
            }
            RunStatus::Exited(wait_res) => {
                // Flush any unterminated trailing line after pipes have closed.
                line_acc.finish(&mut outcome, &mut emit);

                if outcome.saw_agent_end {
                    return AttemptResult::Success {
                        reply: outcome.reply,
                        session_id: outcome.session_id,
                    };
                }

                let (exit_failed, exit_desc) = match wait_res {
                    Ok(0) => (false, String::new()),
                    Ok(code) => (true, format!("exit status {code}")),
                    Err(err) => (true, err.to_string()),
                };

                let stderr_text = stderr_buf.as_lossy_string();
                let stderr_tail = tail_utf8(&stderr_text, ERR_DETAIL_TAIL_BYTES)
                    .trim()
                    .to_owned();

                let retryable = outcome.lines > 0 || (resume && exit_failed);
                if retryable {
                    let detail = if !outcome.err_line.is_empty() {
                        outcome.err_line
                    } else {
                        stderr_tail
                    };
                    AttemptResult::Retryable(ExecutorError::Incomplete {
                        exit_desc,
                        lines: outcome.lines,
                        detail,
                    })
                } else {
                    AttemptResult::Fatal(ExecutorError::Failed {
                        exit_desc,
                        detail: stderr_tail,
                    })
                }
            }
        }
    }
}

enum AttemptResult {
    Success { reply: String, session_id: String },
    Retryable(ExecutorError),
    Fatal(ExecutorError),
}

enum RunStatus {
    Cancelled,
    TimedOut,
    Exited(Result<i32, arbitrate_tools::bgjob::BgJobError>),
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SeekOutcome {
    reply: String,
    session_id: String,
    saw_agent_end: bool,
    err_line: String,
    lines: usize,
}

impl SeekOutcome {
    fn fold(&mut self, ev: &RunEvent) {
        self.lines += 1;
        match ev.kind.as_str() {
            "text_delta" => {
                if !ev.reasoning {
                    self.reply.push_str(&ev.delta);
                }
            }
            "agent_end" => {
                self.saw_agent_end = true;
                self.session_id = ev.session_id.clone();
            }
            "error" => {
                self.err_line = ev.error.clone();
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct LineAccumulator {
    buf: Vec<u8>,
}

impl LineAccumulator {
    fn push_chunk<F>(&mut self, chunk: &[u8], out: &mut SeekOutcome, emit: &mut Option<&mut F>)
    where
        F: FnMut(RunEvent),
    {
        let mut scan_from = self.buf.len();
        self.buf.extend_from_slice(chunk);
        while let Some(rel) = self.buf[scan_from..].iter().position(|&b| b == b'\n') {
            let pos = scan_from + rel;
            let line = self.buf[..pos].to_vec();
            self.buf.drain(..=pos);
            scan_from = 0;
            Self::process_line(&line, out, emit);
        }
    }

    fn finish<F>(&mut self, out: &mut SeekOutcome, emit: &mut Option<&mut F>)
    where
        F: FnMut(RunEvent),
    {
        if !self.buf.is_empty() {
            let line = std::mem::take(&mut self.buf);
            Self::process_line(&line, out, emit);
        }
    }

    fn process_line<F>(raw: &[u8], out: &mut SeekOutcome, emit: &mut Option<&mut F>)
    where
        F: FnMut(RunEvent),
    {
        let mut slice = raw;
        while let Some(&last) = slice.last() {
            if last == b'\r' || last == b'\n' {
                slice = &slice[..slice.len() - 1];
            } else {
                break;
            }
        }
        if slice.is_empty() {
            return;
        }
        let Ok(ev) = serde_json::from_slice::<RunEvent>(slice) else {
            return;
        };
        if ev.kind.is_empty() {
            return;
        }
        out.fold(&ev);
        if let Some(cb) = emit.as_mut() {
            cb(ev);
        }
    }
}

struct TailBuf {
    cap: usize,
    buf: Vec<u8>,
}

impl TailBuf {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            buf: Vec::new(),
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        if self.cap == 0 || chunk.is_empty() {
            return;
        }
        if chunk.len() >= self.cap {
            self.buf.clear();
            self.buf.extend_from_slice(&chunk[chunk.len() - self.cap..]);
            return;
        }
        let overflow = (self.buf.len() + chunk.len()).saturating_sub(self.cap);
        if overflow > 0 {
            self.buf.drain(..overflow);
        }
        self.buf.extend_from_slice(chunk);
    }

    fn as_lossy_string(&self) -> String {
        String::from_utf8_lossy(&self.buf).into_owned()
    }
}

/// Returns the last at most `max_bytes` of `s`, aligned forward to a valid UTF-8 boundary.
fn tail_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len() - max_bytes;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

fn has_nul_os(s: &std::ffi::OsStr) -> bool {
    s.to_string_lossy().contains('\0')
}

#[cfg(test)]
fn parse_seek_jsonl(data: &[u8]) -> SeekOutcome {
    let mut acc = LineAccumulator::default();
    let mut out = SeekOutcome::default();
    let mut none: Option<&mut fn(RunEvent)> = None;
    acc.push_chunk(data, &mut out, &mut none);
    acc.finish(&mut out, &mut none);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mirrors upstream TestParseSeekJSONL (all 6 subcases).
    #[test]
    fn parse_seek_jsonl_all_six_upstream_cases() {
        // 1. happy stream
        let happy = concat!(
            r#"{"type":"turn_start","index":1}"#,
            "\n",
            r#"{"type":"text_delta","delta":"hello "}"#,
            "\n",
            r#"{"type":"text_delta","delta":"thinking","reasoning":true}"#,
            "\n",
            r#"{"type":"text_delta","delta":"world"}"#,
            "\n",
            r#"{"type":"agent_end","turns":1,"session_id":"sess-42"}"#,
            "\n"
        );
        let got = parse_seek_jsonl(happy.as_bytes());
        assert_eq!(got.reply, "hello world");
        assert_eq!(got.session_id, "sess-42");
        assert!(got.saw_agent_end);
        assert_eq!(got.lines, 5);
        assert!(got.err_line.is_empty());

        // 2. crlf tolerated
        let crlf = "{\"type\":\"text_delta\",\"delta\":\"hi\"}\r\n{\"type\":\"agent_end\",\"session_id\":\"s-crlf\"}\r\n";
        let got = parse_seek_jsonl(crlf.as_bytes());
        assert_eq!(got.reply, "hi");
        assert_eq!(got.session_id, "s-crlf");
        assert!(got.saw_agent_end);
        assert_eq!(got.lines, 2);

        // 3. malformed line skipped (plus empty type skipped)
        let malformed = "not json at all\n{\"type\":\"\"}\n{\"type\":\"text_delta\",\"delta\":\"ok\"}\n{broken\n";
        let got = parse_seek_jsonl(malformed.as_bytes());
        assert_eq!(got.reply, "ok");
        assert!(!got.saw_agent_end);
        assert_eq!(got.lines, 1);

        // 4. error line captured
        let err_stream = "{\"type\":\"text_delta\",\"delta\":\"partial\"}\n{\"type\":\"error\",\"error\":\"api rate limit\"}\n";
        let got = parse_seek_jsonl(err_stream.as_bytes());
        assert_eq!(got.reply, "partial");
        assert!(!got.saw_agent_end);
        assert_eq!(got.err_line, "api rate limit");
        assert_eq!(got.lines, 2);

        // 5. empty
        let got = parse_seek_jsonl(b"");
        assert_eq!(got, SeekOutcome::default());

        // 6. agent_end without session id (and no trailing newline)
        let no_sid = r#"{"type":"agent_end","turns":0}"#;
        let got = parse_seek_jsonl(no_sid.as_bytes());
        assert!(got.saw_agent_end);
        assert!(got.session_id.is_empty());
        assert!(got.reply.is_empty());
        assert_eq!(got.lines, 1);
    }

    #[test]
    fn line_accumulator_handles_split_multibyte_utf8_chunks() {
        let line = "{\"type\":\"text_delta\",\"delta\":\"你好世界\"}\n".as_bytes();
        // Split right in the middle of a 3-byte Chinese UTF-8 character.
        let split_at = line.len() - 6;
        let mut acc = LineAccumulator::default();
        let mut out = SeekOutcome::default();
        let mut events = Vec::new();
        let mut emit = |ev: RunEvent| events.push(ev);
        let mut opt = Some(&mut emit);

        acc.push_chunk(&line[..split_at], &mut out, &mut opt);
        assert_eq!(out.lines, 0);
        acc.push_chunk(&line[split_at..], &mut out, &mut opt);
        acc.finish(&mut out, &mut opt);

        assert_eq!(out.lines, 1);
        assert_eq!(out.reply, "你好世界");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].delta, "你好世界");
    }

    #[test]
    fn tail_buf_and_tail_utf8_preserve_tail_safely() {
        let mut tb = TailBuf::new(10);
        tb.push(b"012345");
        tb.push(b"6789ABCDEF");
        assert_eq!(tb.as_lossy_string(), "6789ABCDEF");

        let mut tb2 = TailBuf::new(8);
        tb2.push(b"hello");
        tb2.push(b"world!");
        assert_eq!(tb2.as_lossy_string(), "loworld!");

        // Multi-byte UTF-8 boundary slicing never panics.
        let zh = "错误详情：数据库连接失败";
        let t = tail_utf8(zh, 7);
        assert!(t.len() <= 7);
        assert!(zh.ends_with(t));
        assert_eq!(tail_utf8(zh, 100), zh);
    }
}
