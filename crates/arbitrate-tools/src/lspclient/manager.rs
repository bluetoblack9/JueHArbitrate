//! Session-scoped 3-language LSP manager with zero-`.await` tracked cold-start,
//! unified batch `EntryState::Closing { batch_id, attempts }`, and shutdown re-read.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::cancel::CancelSource;

use super::client::{Client, DrainAbortHook, DrainHooks, DrainTimeoutHook, wait_attempt_rx};
use super::types::{
    CallOptions, LanguageSpec, Location, LspError, MissingBinaryError, Position, ServerConfig,
};
use super::{DEFAULT_INIT_TIMEOUT, SHUTDOWN_TIMEOUT};

pub const LANGUAGES: &[LanguageSpec] = &[
    LanguageSpec {
        id: "go",
        name: "gopls",
        command: "gopls",
        args: &[],
        install: "go install golang.org/x/tools/gopls@latest",
        exts: &[".go"],
        root_markers: &["go.work", "go.mod"],
    },
    LanguageSpec {
        id: "python",
        name: "pyright",
        command: "pyright-langserver",
        args: &["--stdio"],
        install: "npm i -g pyright (or pip install pyright)",
        exts: &[".py", ".pyi"],
        root_markers: &[
            "pyproject.toml",
            "setup.py",
            "setup.cfg",
            "requirements.txt",
            "Pipfile",
        ],
    },
    LanguageSpec {
        id: "typescript",
        name: "typescript-language-server",
        command: "typescript-language-server",
        args: &["--stdio"],
        install: "npm i -g typescript-language-server typescript",
        exts: &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"],
        root_markers: &["tsconfig.json", "jsconfig.json", "package.json"],
    },
];

/// Detects the configured language spec for `file` by case-insensitive extension.
pub fn detect_language(file: &Path) -> Option<LanguageSpec> {
    let ext = file.extension()?.to_str()?;
    let dotted = format!(".{}", ext.to_ascii_lowercase());
    LANGUAGES
        .iter()
        .copied()
        .find(|spec| spec.exts.contains(&dotted.as_str()))
}

/// Converts a filesystem path into a properly percent-encoded UTF-8 `file://` URI.
pub fn path_to_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let normalized = raw.replace('\\', "/");

    // Windows UNC `//server/share/path` or `//?/UNC/server/share/path`
    if let Some(rest) = normalized
        .strip_prefix("//?/UNC/")
        .or_else(|| normalized.strip_prefix("//"))
    {
        if let Some((host, tail)) = rest.split_once('/') {
            return format!("file://{}/{}", host, encode_uri_path(tail));
        }
        return format!("file://{rest}");
    }

    let stripped = normalized.strip_prefix("//?/").unwrap_or(&normalized);
    if stripped.starts_with('/') {
        format!("file://{}", encode_uri_path(stripped))
    } else {
        // Windows drive path `C:/...` -> `file:///C:/...`
        format!("file:///{}", encode_uri_path(stripped))
    }
}

/// Decodes a `file://` URI back into a filesystem [`PathBuf`] (supports UTF-8 `%HH`,
/// `file://localhost/...`, Windows drive letters including `%3A`, and UNC hosts).
pub fn uri_to_path(uri: &str) -> Result<PathBuf, LspError> {
    let rest = uri
        .strip_prefix("file://")
        .ok_or_else(|| LspError::Protocol(format!("not a file:// URI: {uri:?}")))?;

    let (host, path_part) = if rest.starts_with('/') {
        ("", rest)
    } else if let Some((h, _)) = rest.split_once('/') {
        (h, &rest[h.len()..])
    } else {
        return Err(LspError::Protocol(format!(
            "malformed file:// URI: {uri:?}"
        )));
    };

    let decoded = percent_decode_utf8(path_part)?;

    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        // UNC path `file://server/share/...`
        #[cfg(windows)]
        {
            let win = decoded.replace('/', "\\");
            return Ok(PathBuf::from(format!("\\\\{host}{win}")));
        }
        #[cfg(not(windows))]
        {
            return Ok(PathBuf::from(format!("//{host}{decoded}")));
        }
    }

    // Handle `/C:/...` Windows drive prefix
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        #[cfg(windows)]
        {
            return Ok(PathBuf::from(decoded[1..].replace('/', "\\")));
        }
        #[cfg(not(windows))]
        {
            return Ok(PathBuf::from(&decoded[1..]));
        }
    }

    Ok(PathBuf::from(decoded))
}

fn encode_uri_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let safe =
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':');
        if safe {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn percent_decode_utf8(s: &str) -> Result<String, LspError> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(LspError::Protocol(format!(
                    "truncated percent-encoding in {s:?}"
                )));
            }
            let hi = hex_val(bytes[i + 1])
                .ok_or_else(|| LspError::Protocol(format!("bad percent-encoding in {s:?}")))?;
            let lo = hex_val(bytes[i + 2])
                .ok_or_else(|| LspError::Protocol(format!("bad percent-encoding in {s:?}")))?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|e| LspError::Protocol(format!("non-UTF-8 URI path: {e}")))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Zero-`.await` synchronous launch tracking handle
// ---------------------------------------------------------------------------

struct TrackedClients {
    closed: bool,
    clients: Vec<Arc<Client>>,
}

/// Synchronous handle passed to launchers so newly spawned clients are registered
/// with zero `.await` cancellation points between OS process spawn and tracking.
#[derive(Clone)]
pub struct LaunchHandle {
    tracked: Arc<StdMutex<TrackedClients>>,
}

impl fmt::Debug for LaunchHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchHandle").finish()
    }
}

impl LaunchHandle {
    /// Pure synchronous spawn + track in one zero-`.await` critical sequence.
    pub fn spawn_server(&self, cfg: &ServerConfig) -> Result<Arc<Client>, LspError> {
        {
            let guard = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
            if guard.closed {
                return Err(LspError::Closed);
            }
        }
        let client = Client::start_server(cfg)?;
        let mut guard = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        guard.clients.push(Arc::clone(&client));
        if guard.closed {
            return Err(LspError::Closed);
        }
        Ok(client)
    }

    /// Pure synchronous registration for custom/test launchers.
    pub fn track(&self, client: Arc<Client>) {
        let mut guard = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        guard.clients.push(client);
    }
}

pub type LauncherFuture = Pin<Box<dyn Future<Output = Result<Arc<Client>, LspError>> + Send>>;
pub type LauncherFn = Arc<dyn Fn(LanguageSpec, LaunchHandle) -> LauncherFuture + Send + Sync>;

// ---------------------------------------------------------------------------
// Unified batch EntryState & Manager
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum StartOutcome {
    Pending,
    Ready(Arc<Client>),
    Failed(LspError),
}

#[derive(Clone)]
struct ClosingAttempt {
    client: Arc<Client>,
    #[allow(dead_code)]
    round: u64,
    attempt_rx: watch::Receiver<Option<Result<(), String>>>,
}

enum EntryState {
    Starting {
        id: u64,
        notify_rx: watch::Receiver<StartOutcome>,
        coord_done_rx: watch::Receiver<bool>,
    },
    Ready(Arc<Client>),
    /// Unified closing state for both single-client (len == 1) and multi-client retry batches.
    Closing {
        batch_id: u64,
        attempts: Vec<ClosingAttempt>,
    },
    CleanupFailed {
        clients: Vec<Arc<Client>>,
        error: String,
    },
}

struct ManagerState {
    entries: HashMap<String, EntryState>,
    unreaped: HashMap<String, (Vec<Arc<Client>>, String)>,
    next_start_id: u64,
    next_batch_id: u64,
    shutdown: bool,
}

struct ManagerInner {
    root_dir: PathBuf,
    init_timeout: Duration,
    session_cancel: CancelSource,
    launcher: LauncherFn,
    state: StdMutex<ManagerState>,
}

/// Session-scoped LSP server manager (lazy start, per-language cache, unified batch close).
pub struct Manager {
    inner: Arc<ManagerInner>,
}

impl fmt::Debug for Manager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("Manager")
            .field("root_dir", &self.inner.root_dir)
            .field("entries", &guard.entries.len())
            .field("shutdown", &guard.shutdown)
            .finish()
    }
}

impl Manager {
    /// Creates a new [`Manager`] rooted at `root_dir` using default `PATH` server launching.
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self::with_launcher(root_dir, Arc::new(default_launcher))
    }

    /// Creates a new [`Manager`] with an injectable [`LauncherFn`] (for tests or custom servers).
    pub fn with_launcher(root_dir: impl Into<PathBuf>, launcher: LauncherFn) -> Self {
        let (session_cancel, _sig) = CancelSource::new();
        Self {
            inner: Arc::new(ManagerInner {
                root_dir: root_dir.into(),
                init_timeout: DEFAULT_INIT_TIMEOUT,
                session_cancel,
                launcher,
                state: StdMutex::new(ManagerState {
                    entries: HashMap::new(),
                    unreaped: HashMap::new(),
                    next_start_id: 0,
                    next_batch_id: 0,
                    shutdown: false,
                }),
            }),
        }
    }

    /// Resolves all references to the symbol at 0-based `pos` in `abs_file`.
    pub async fn references(
        &self,
        abs_file: &Path,
        content: &str,
        pos: Position,
        opts: &CallOptions,
    ) -> Result<Vec<Location>, LspError> {
        let lang = detect_language(abs_file).ok_or_else(|| {
            let ext = abs_file
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| format!(".{e}"))
                .unwrap_or_default();
            LspError::UnsupportedLanguage(ext)
        })?;

        let deadline = opts.timeout.map(|d| Instant::now() + d);
        let uri = path_to_uri(abs_file);

        for attempt in 0..2usize {
            let rem_opts = CallOptions {
                timeout: remaining_from(deadline),
                cancel: opts.cancel.clone(),
            };
            let client = self
                .select_or_start_client(lang, abs_file, &rem_opts)
                .await?;
            let hooks = make_drain_hooks(Arc::clone(&self.inner), lang.id.to_string());
            let call_opts = CallOptions {
                timeout: remaining_from(deadline),
                cancel: opts.cancel.clone(),
            };
            match client
                .sync_and_references_with_hook(
                    &uri,
                    lang.id,
                    content,
                    pos,
                    true,
                    &call_opts,
                    Some(hooks),
                )
                .await
            {
                Ok(locs) => return Ok(locs),
                Err(LspError::ClosedBeforeSend) if attempt == 0 => {
                    // Zero frames were sent to the stale client -> re-select once under original deadline & cancel.
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
        Err(LspError::Closed)
    }

    /// Gracefully shuts down all language servers, re-reads entries after graceful wait
    /// to reuse any concurrent `Closing` batch, and returns any clients still failing close.
    pub async fn shutdown(&self) -> Vec<(String, LspError)> {
        enum SnapshotItem {
            Starting {
                lang_id: String,
                coord_done_rx: watch::Receiver<bool>,
            },
            Ready {
                lang_id: String,
                client: Arc<Client>,
            },
            Closing {
                lang_id: String,
                batch_id: u64,
                attempts: Vec<ClosingAttempt>,
            },
            CleanupFailed {
                lang_id: String,
            },
        }

        let items: Vec<SnapshotItem> = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            self.inner.session_cancel.cancel();

            let mut out = Vec::new();
            for (lang_id, entry) in &guard.entries {
                match entry {
                    EntryState::Starting { coord_done_rx, .. } => {
                        out.push(SnapshotItem::Starting {
                            lang_id: lang_id.clone(),
                            coord_done_rx: coord_done_rx.clone(),
                        });
                    }
                    EntryState::Ready(client) => {
                        out.push(SnapshotItem::Ready {
                            lang_id: lang_id.clone(),
                            client: Arc::clone(client),
                        });
                    }
                    EntryState::Closing { batch_id, attempts } => {
                        out.push(SnapshotItem::Closing {
                            lang_id: lang_id.clone(),
                            batch_id: *batch_id,
                            attempts: attempts.clone(),
                        });
                    }
                    EntryState::CleanupFailed { .. } => {
                        out.push(SnapshotItem::CleanupFailed {
                            lang_id: lang_id.clone(),
                        });
                    }
                }
            }
            out
        };

        let mut failures: Vec<(String, LspError)> = Vec::new();

        for item in items {
            match item {
                SnapshotItem::Starting {
                    lang_id,
                    mut coord_done_rx,
                } => {
                    // Never abort coordinator_task: wait for it to finish reaping tracked_clients.
                    while !*coord_done_rx.borrow_and_update() {
                        if coord_done_rx.changed().await.is_err() {
                            break;
                        }
                    }
                    let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(EntryState::CleanupFailed { error, .. }) =
                        guard.entries.get(&lang_id)
                    {
                        failures.push((lang_id, LspError::CloseFailed(error.clone())));
                    }
                }
                SnapshotItem::Ready { lang_id, client } => {
                    // Best-effort 2s graceful `shutdown` + `exit` outside Manager lock.
                    let graceful_opts = CallOptions {
                        timeout: Some(SHUTDOWN_TIMEOUT),
                        cancel: None,
                    };
                    client.shutdown(&graceful_opts).await;

                    // Re-lock and inspect the LATEST entry state (never trust stale Ready snapshot!).
                    let batch = {
                        let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                        match guard.entries.get(&lang_id) {
                            None => None,
                            Some(EntryState::Closing { batch_id, attempts }) => {
                                Some((*batch_id, attempts.clone()))
                            }
                            Some(EntryState::Ready(cur_cli)) => {
                                let cur = Arc::clone(cur_cli);
                                let (bid, attempts) =
                                    start_closing_batch_locked(&mut guard, &lang_id, vec![cur]);
                                Some((bid, attempts))
                            }
                            Some(EntryState::CleanupFailed { clients, .. }) => {
                                let clis = clients.clone();
                                let (bid, attempts) =
                                    start_closing_batch_locked(&mut guard, &lang_id, clis);
                                Some((bid, attempts))
                            }
                            Some(EntryState::Starting { .. }) => None,
                        }
                    };
                    if let Some((batch_id, attempts)) = batch
                        && let Err(err) = await_and_commit_closing_batch(
                            &self.inner,
                            &lang_id,
                            batch_id,
                            attempts,
                            &CallOptions::default(),
                        )
                        .await
                    {
                        failures.push((lang_id, err));
                    }
                }
                SnapshotItem::Closing {
                    lang_id,
                    batch_id,
                    attempts,
                } => {
                    if let Err(err) = await_and_commit_closing_batch(
                        &self.inner,
                        &lang_id,
                        batch_id,
                        attempts,
                        &CallOptions::default(),
                    )
                    .await
                    {
                        failures.push((lang_id, err));
                    }
                }
                SnapshotItem::CleanupFailed { lang_id } => {
                    let batch = {
                        let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                        match guard.entries.get(&lang_id) {
                            Some(EntryState::Closing { batch_id, attempts }) => {
                                Some((*batch_id, attempts.clone()))
                            }
                            Some(EntryState::CleanupFailed { clients, .. }) => {
                                let clis = clients.clone();
                                let (bid, attempts) =
                                    start_closing_batch_locked(&mut guard, &lang_id, clis);
                                Some((bid, attempts))
                            }
                            _ => None,
                        }
                    };
                    if let Some((batch_id, attempts)) = batch
                        && let Err(err) = await_and_commit_closing_batch(
                            &self.inner,
                            &lang_id,
                            batch_id,
                            attempts,
                            &CallOptions::default(),
                        )
                        .await
                    {
                        failures.push((lang_id, err));
                    }
                }
            }
        }

        failures
    }

    async fn select_or_start_client(
        &self,
        lang: LanguageSpec,
        abs_file: &Path,
        opts: &CallOptions,
    ) -> Result<Arc<Client>, LspError> {
        let deadline = opts.timeout.map(|d| Instant::now() + d);

        loop {
            if let Some(ref c) = opts.cancel
                && c.is_cancelled()
            {
                return Err(LspError::Cancelled);
            }
            if let Some(d) = deadline
                && Instant::now() >= d
            {
                return Err(LspError::Timeout);
            }

            enum Action {
                UseReady(Arc<Client>),
                WaitStarting(watch::Receiver<StartOutcome>),
                WaitClosing {
                    batch_id: u64,
                    attempts: Vec<ClosingAttempt>,
                },
            }

            let action = {
                let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                if guard.shutdown {
                    return Err(LspError::Closed);
                }

                match guard.entries.get(lang.id) {
                    Some(EntryState::Ready(client)) if client.is_alive() => {
                        Action::UseReady(Arc::clone(client))
                    }
                    Some(EntryState::Ready(dead_client)) => {
                        let c = Arc::clone(dead_client);
                        let (batch_id, attempts) =
                            start_closing_batch_locked(&mut guard, lang.id, vec![c]);
                        Action::WaitClosing { batch_id, attempts }
                    }
                    Some(EntryState::Starting { notify_rx, .. }) => {
                        Action::WaitStarting(notify_rx.clone())
                    }
                    Some(EntryState::Closing { batch_id, attempts }) => Action::WaitClosing {
                        batch_id: *batch_id,
                        attempts: attempts.clone(),
                    },
                    Some(EntryState::CleanupFailed { clients, .. }) => {
                        let clis = clients.clone();
                        let (batch_id, attempts) =
                            start_closing_batch_locked(&mut guard, lang.id, clis);
                        Action::WaitClosing { batch_id, attempts }
                    }
                    None => {
                        guard.next_start_id = guard.next_start_id.wrapping_add(1);
                        let start_id = guard.next_start_id;
                        let (notify_tx, notify_rx) = watch::channel(StartOutcome::Pending);
                        let (coord_done_tx, coord_done_rx) = watch::channel(false);
                        guard.entries.insert(
                            lang.id.to_string(),
                            EntryState::Starting {
                                id: start_id,
                                notify_rx: notify_rx.clone(),
                                coord_done_rx,
                            },
                        );
                        spawn_coordinator(
                            Arc::clone(&self.inner),
                            lang,
                            abs_file.to_path_buf(),
                            start_id,
                            notify_tx,
                            coord_done_tx,
                        );
                        Action::WaitStarting(notify_rx)
                    }
                }
            };

            let rem_opts = CallOptions {
                timeout: remaining_from(deadline),
                cancel: opts.cancel.clone(),
            };

            match action {
                Action::UseReady(client) => return Ok(client),
                Action::WaitStarting(rx) => {
                    return wait_start_outcome(rx, &rem_opts).await;
                }
                Action::WaitClosing { batch_id, attempts } => {
                    await_and_commit_closing_batch(
                        &self.inner,
                        lang.id,
                        batch_id,
                        attempts,
                        &rem_opts,
                    )
                    .await?;
                    // Batch succeeded and evicted the entry -> loop to cold-start fresh server!
                }
            }
        }
    }
}

fn start_closing_batch_locked(
    guard: &mut ManagerState,
    lang_id: &str,
    clients: Vec<Arc<Client>>,
) -> (u64, Vec<ClosingAttempt>) {
    guard.next_batch_id = guard.next_batch_id.wrapping_add(1);
    let batch_id = guard.next_batch_id;
    let attempts: Vec<ClosingAttempt> = clients
        .into_iter()
        .map(|client| {
            let att = client.begin_close();
            ClosingAttempt {
                client,
                round: att.round,
                attempt_rx: att.rx,
            }
        })
        .collect();
    guard.entries.insert(
        lang_id.to_string(),
        EntryState::Closing {
            batch_id,
            attempts: attempts.clone(),
        },
    );
    (batch_id, attempts)
}

async fn await_and_commit_closing_batch(
    inner: &Arc<ManagerInner>,
    lang_id: &str,
    batch_id: u64,
    attempts: Vec<ClosingAttempt>,
    opts: &CallOptions,
) -> Result<(), LspError> {
    let deadline = opts.timeout.map(|d| Instant::now() + d);
    let mut failed_clients: Vec<Arc<Client>> = Vec::new();
    let mut first_err: Option<String> = None;

    for att in attempts {
        let rem = CallOptions {
            timeout: remaining_from(deadline),
            cancel: opts.cancel.clone(),
        };
        match wait_attempt_rx(att.attempt_rx, &rem).await {
            Ok(()) => {}
            Err(LspError::Cancelled) => return Err(LspError::Cancelled),
            Err(LspError::Timeout) => return Err(LspError::Timeout),
            Err(LspError::CloseFailed(msg)) => {
                if first_err.is_none() {
                    first_err = Some(msg);
                }
                failed_clients.push(att.client);
            }
            Err(other) => {
                if first_err.is_none() {
                    first_err = Some(other.to_string());
                }
                failed_clients.push(att.client);
            }
        }
    }

    let mut guard = inner.state.lock().unwrap_or_else(|e| e.into_inner());
    let still_same_batch = matches!(
        guard.entries.get(lang_id),
        Some(EntryState::Closing { batch_id: cur, .. }) if *cur == batch_id
    );
    if still_same_batch {
        if failed_clients.is_empty() {
            guard.entries.remove(lang_id);
            guard.unreaped.remove(lang_id);
        } else {
            let err_msg = first_err
                .clone()
                .unwrap_or_else(|| "close batch failed".into());
            if guard.shutdown {
                guard.unreaped.insert(
                    lang_id.to_string(),
                    (failed_clients.clone(), err_msg.clone()),
                );
            }
            guard.entries.insert(
                lang_id.to_string(),
                EntryState::CleanupFailed {
                    clients: failed_clients,
                    error: err_msg,
                },
            );
        }
    }

    match first_err {
        None => Ok(()),
        Some(msg) => Err(LspError::CloseFailed(msg)),
    }
}

fn make_drain_hooks(inner: Arc<ManagerInner>, lang_id: String) -> DrainHooks {
    let inner_timeout = Arc::clone(&inner);
    let lang_timeout = lang_id.clone();
    let on_timeout: DrainTimeoutHook = Arc::new(move |stale_client: Arc<Client>| {
        let inner = Arc::clone(&inner_timeout);
        let lang_id = lang_timeout.clone();
        Box::pin(async move {
            let batch = {
                let mut guard = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                match guard.entries.get(&lang_id) {
                    Some(EntryState::Ready(cur)) if Arc::ptr_eq(cur, &stale_client) => {
                        let (bid, attempts) = start_closing_batch_locked(
                            &mut guard,
                            &lang_id,
                            vec![Arc::clone(&stale_client)],
                        );
                        Some((bid, attempts))
                    }
                    Some(EntryState::Closing { batch_id, attempts })
                        if attempts
                            .iter()
                            .any(|a| Arc::ptr_eq(&a.client, &stale_client)) =>
                    {
                        Some((*batch_id, attempts.clone()))
                    }
                    _ => None,
                }
            };
            if let Some((batch_id, attempts)) = batch {
                let _ = await_and_commit_closing_batch(
                    &inner,
                    &lang_id,
                    batch_id,
                    attempts,
                    &CallOptions::default(),
                )
                .await;
            }
        })
    });

    let on_abort: DrainAbortHook = Arc::new(move |stale_client: Arc<Client>| {
        let mut guard = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(EntryState::Ready(cur)) = guard.entries.get(&lang_id)
            && Arc::ptr_eq(cur, &stale_client)
        {
            let _ =
                start_closing_batch_locked(&mut guard, &lang_id, vec![Arc::clone(&stale_client)]);
        }
    });

    DrainHooks {
        on_timeout,
        on_abort,
    }
}

type LaunchTaskHandle = tokio::task::JoinHandle<Result<Arc<Client>, LspError>>;

fn spawn_coordinator(
    inner: Arc<ManagerInner>,
    lang: LanguageSpec,
    abs_file: PathBuf,
    start_id: u64,
    notify_tx: watch::Sender<StartOutcome>,
    coord_done_tx: watch::Sender<bool>,
) {
    tokio::spawn(async move {
        let tracked = Arc::new(StdMutex::new(TrackedClients {
            closed: false,
            clients: Vec::new(),
        }));
        let handle = LaunchHandle {
            tracked: Arc::clone(&tracked),
        };
        let launcher = Arc::clone(&inner.launcher);
        let root_uri = root_uri_for(&inner.root_dir, &abs_file, lang);
        let init_timeout = inner.init_timeout;
        let session_sig = inner.session_cancel.signal();

        let mut launch_task = tokio::spawn(async move {
            let client = (launcher)(lang, handle).await?;
            let init_opts = CallOptions {
                timeout: Some(init_timeout),
                cancel: None,
            };
            client.initialize(&root_uri, &init_opts).await?;
            Ok::<Arc<Client>, LspError>(client)
        });

        let (launch_result, remaining_task): (
            Result<Arc<Client>, LspError>,
            Option<LaunchTaskHandle>,
        ) = tokio::select! {
            res = &mut launch_task => {
                let r = match res {
                    Ok(Ok(client)) => Ok(client),
                    Ok(Err(err)) => Err(err),
                    Err(join_err) => Err(LspError::Protocol(format!("launch task panicked: {join_err}"))),
                };
                (r, None)
            }
            _ = session_sig.cancelled() => {
                (Err(LspError::Closed), Some(launch_task))
            }
            _ = tokio::time::sleep(init_timeout) => {
                (Err(LspError::Timeout), Some(launch_task))
            }
        };

        if let Ok(client) = launch_result {
            let committed = {
                let mut guard = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let is_mine = matches!(
                    guard.entries.get(lang.id),
                    Some(EntryState::Starting { id, .. }) if *id == start_id
                );
                if !guard.shutdown && !session_sig.is_cancelled() && is_mine {
                    guard
                        .entries
                        .insert(lang.id.to_string(), EntryState::Ready(Arc::clone(&client)));
                    true
                } else {
                    false
                }
            };
            if committed {
                let _ = notify_tx.send_replace(StartOutcome::Ready(client));
                let _ = coord_done_tx.send_replace(true);
                return;
            }
            // Session shut down right after launch succeeded: make sure `client` is in tracked & reaped.
            tracked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clients
                .push(client);
            let err = LspError::Closed;
            reap_starting_tracked(
                inner,
                lang,
                start_id,
                tracked,
                remaining_task,
                err,
                notify_tx,
                coord_done_tx,
            )
            .await;
            return;
        }

        let err = launch_result.unwrap_err();
        reap_starting_tracked(
            inner,
            lang,
            start_id,
            tracked,
            remaining_task,
            err,
            notify_tx,
            coord_done_tx,
        )
        .await;
    });
}

#[allow(clippy::too_many_arguments)]
async fn reap_starting_tracked(
    inner: Arc<ManagerInner>,
    lang: LanguageSpec,
    start_id: u64,
    tracked: Arc<StdMutex<TrackedClients>>,
    launch_task: Option<LaunchTaskHandle>,
    err: LspError,
    notify_tx: watch::Sender<StartOutcome>,
    coord_done_tx: watch::Sender<bool>,
) {
    // Synchronously close tracking, abort & await launch_task so no new clients can be pushed.
    {
        let mut t = tracked.lock().unwrap_or_else(|e| e.into_inner());
        t.closed = true;
    }
    if let Some(task) = launch_task {
        task.abort();
        let _ = task.await;
    }

    let mut unique_clients: Vec<Arc<Client>> = Vec::new();
    {
        let mut t = tracked.lock().unwrap_or_else(|e| e.into_inner());
        for c in t.clients.drain(..) {
            if !unique_clients.iter().any(|u| Arc::ptr_eq(u, &c)) {
                unique_clients.push(c);
            }
        }
    }

    // Exclusively close every tracked client from this Starting attempt.
    let mut failed_clients: Vec<Arc<Client>> = Vec::new();
    let mut close_err: Option<String> = None;
    for cli in unique_clients {
        if let Err(LspError::CloseFailed(msg)) = cli.begin_close().wait().await {
            if close_err.is_none() {
                close_err = Some(msg);
            }
            failed_clients.push(cli);
        }
    }

    let final_err = {
        let mut guard = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let is_mine = matches!(
            guard.entries.get(lang.id),
            Some(EntryState::Starting { id, .. }) if *id == start_id
        );
        if failed_clients.is_empty() {
            if is_mine {
                guard.entries.remove(lang.id);
            }
            err
        } else {
            let msg = close_err.unwrap_or_else(|| "close failed during cold start".into());
            if guard.shutdown {
                guard
                    .unreaped
                    .insert(lang.id.to_string(), (failed_clients.clone(), msg.clone()));
            }
            if is_mine {
                guard.entries.insert(
                    lang.id.to_string(),
                    EntryState::CleanupFailed {
                        clients: failed_clients,
                        error: msg.clone(),
                    },
                );
            }
            LspError::CloseFailed(msg)
        }
    };

    let _ = notify_tx.send_replace(StartOutcome::Failed(final_err));
    let _ = coord_done_tx.send_replace(true);
}

async fn wait_start_outcome(
    mut rx: watch::Receiver<StartOutcome>,
    opts: &CallOptions,
) -> Result<Arc<Client>, LspError> {
    let deadline = opts.timeout.map(|d| tokio::time::Instant::now() + d);
    loop {
        match rx.borrow_and_update().clone() {
            StartOutcome::Ready(c) => return Ok(c),
            StartOutcome::Failed(e) => return Err(e),
            StartOutcome::Pending => {}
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
                        StartOutcome::Ready(c) => Ok(c),
                        StartOutcome::Failed(e) => Err(e),
                        StartOutcome::Pending => Err(LspError::Closed),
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

fn root_uri_for(fallback_root: &Path, abs_file: &Path, lang: LanguageSpec) -> String {
    let mut dir = abs_file.parent();
    while let Some(d) = dir {
        for marker in lang.root_markers {
            if d.join(marker).exists() {
                return path_to_uri(d);
            }
        }
        dir = d.parent();
    }
    path_to_uri(fallback_root)
}

fn default_launcher(lang: LanguageSpec, handle: LaunchHandle) -> LauncherFuture {
    Box::pin(async move {
        let Some(resolved) = find_in_path(lang.command) else {
            return Err(LspError::MissingBinary(MissingBinaryError {
                command: lang.command.to_string(),
                install: lang.install.to_string(),
            }));
        };
        let cfg = ServerConfig {
            command: resolved.to_string_lossy().into_owned(),
            args: lang.args.iter().map(|s| (*s).to_string()).collect(),
            env: Vec::new(),
        };
        handle.spawn_server(&cfg)
    })
}

fn find_in_path(command: &str) -> Option<PathBuf> {
    let cmd_path = Path::new(command);
    if cmd_path.components().count() > 1 {
        return cmd_path.is_file().then(|| cmd_path.to_path_buf());
    }
    let path_env = std::env::var_os("PATH")?;
    #[cfg(windows)]
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();

    for dir in std::env::split_paths(&path_env) {
        let direct = dir.join(command);
        if direct.is_file() {
            return Some(direct);
        }
        #[cfg(windows)]
        {
            for ext in &exts {
                let candidate = dir.join(format!("{command}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn remaining_from(deadline: Option<Instant>) -> Option<Duration> {
    deadline.map(|d| d.saturating_duration_since(Instant::now()))
}
