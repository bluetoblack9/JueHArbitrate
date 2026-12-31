//! Multi-frontend fan-in supervisor, 3-phase graceful drain, and single-source-of-truth
//! `exit_code` (0 / 1 / 2) contract.

use crate::controlplane::frontend::{BoxFuture, Frontend, FrontendError, Inbound};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

/// Default shared inbound queue buffer depth.
pub const DEFAULT_SERVE_QUEUE_DEPTH: usize = 64;
/// Default shutdown drain budget before in-flight queued work is declared dropped.
pub const DEFAULT_SERVE_DRAIN_WAIT: Duration = Duration::from_secs(10);
/// Default handler settlement grace (applied once live, then once after handler cancel).
pub const DEFAULT_SERVE_HANDLER_GRACE: Duration = Duration::from_secs(5);

/// Process exit code: shutdown drained cleanly and no frontend layer failure occurred.
pub const EXIT_CLEAN: i32 = 0;
/// Process exit code: drain deadline exceeded or generic runtime failure.
pub const EXIT_DRAIN_INCOMPLETE: i32 = 1;
/// Process exit code: frontend-layer configuration error or all frontends went down.
pub const EXIT_FRONTENDS_DOWN: i32 = 2;

/// Minimal frontend ingress slice consumed by [`serve`].
pub trait ServeSource<M: Send + 'static>: Send + Sync {
    fn name(&self) -> &str;

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<M>,
    ) -> BoxFuture<'a, Result<(), FrontendError>>;
}

/// Zero-adapter implementation so heterogeneous `Vec<Arc<dyn Frontend>>` drives [`serve`] directly.
impl ServeSource<Inbound> for Arc<dyn Frontend> {
    fn name(&self) -> &str {
        self.as_ref().name()
    }

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<Inbound>,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        self.as_ref().run(cancel, inbound)
    }
}

/// Tuning knobs for [`serve`]. Zero fields fall back to module defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServeConfig {
    pub queue_depth: usize,
    pub drain_wait: Duration,
    pub handler_grace: Duration,
}

impl ServeConfig {
    fn with_defaults(mut self) -> Self {
        if self.queue_depth == 0 {
            self.queue_depth = DEFAULT_SERVE_QUEUE_DEPTH;
        }
        if self.drain_wait.is_zero() {
            self.drain_wait = DEFAULT_SERVE_DRAIN_WAIT;
        }
        if self.handler_grace.is_zero() {
            self.handler_grace = DEFAULT_SERVE_HANDLER_GRACE;
        }
        self
    }
}

/// Errors surfaced by [`serve`] and mapped to supervisor exit codes by [`exit_code`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServeError {
    /// Configuration error: empty source list, empty name, or duplicate frontend name.
    NoFrontends(String),
    /// Last surviving frontend failed (error or panic) while `serve` was live; drain completed.
    FrontendsDown,
    /// Shutdown drain or handler grace timed out with in-flight work unfinished.
    DrainIncomplete,
    /// Both all frontends went down AND subsequent shutdown drain/grace timed out.
    FrontendsDownAndDrainIncomplete,
    /// Generic non-frontend runtime error (maps to [`EXIT_DRAIN_INCOMPLETE`] = 1).
    Other(String),
}

impl fmt::Display for ServeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFrontends(msg) => {
                write!(f, "controlplane: serve: no usable frontends: {msg}")
            }
            Self::FrontendsDown => {
                f.write_str("controlplane: serve: all frontends stopped on errors")
            }
            Self::DrainIncomplete => {
                f.write_str("controlplane: serve: drain deadline exceeded, in-flight work dropped")
            }
            Self::FrontendsDownAndDrainIncomplete => f.write_str(
                "controlplane: serve: all frontends stopped on errors; drain deadline exceeded, in-flight work dropped",
            ),
            Self::Other(msg) => write!(f, "controlplane: serve: {msg}"),
        }
    }
}

impl std::error::Error for ServeError {}

/// Single authoritative mapping from `Option<&ServeError>` to supervisor exit code (0 / 1 / 2).
pub fn exit_code(err: Option<&ServeError>) -> i32 {
    match err {
        None => EXIT_CLEAN,
        Some(
            ServeError::DrainIncomplete
            | ServeError::FrontendsDownAndDrainIncomplete
            | ServeError::Other(_),
        ) => EXIT_DRAIN_INCOMPLETE,
        Some(ServeError::NoFrontends(_) | ServeError::FrontendsDown) => EXIT_FRONTENDS_DOWN,
    }
}

struct CancelOnDrop(Arc<CancelSource>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Ensures `alive`, `all_frontends_down`, and `stop_ingress` are updated strictly BEFORE
/// `tx_guard` drops, establishing a happens-before edge with `rx.recv() == None`.
struct FrontendExitGuard<M> {
    name: String,
    alive: Arc<AtomicUsize>,
    fe_cancel: CancelSignal,
    all_frontends_down: Arc<AtomicBool>,
    stop_ingress: Arc<CancelSource>,
    tx_guard: Option<mpsc::Sender<M>>,
    failed: bool,
}

impl<M> FrontendExitGuard<M> {
    fn record(&mut self, res: Result<(), FrontendError>) {
        match res {
            Ok(()) => self.failed = false,
            Err(err) => {
                self.failed = true;
                if !self.fe_cancel.is_cancelled() {
                    eprintln!("controlplane: serve: frontend {} down: {err}", self.name);
                }
            }
        }
    }
}

impl<M> Drop for FrontendExitGuard<M> {
    fn drop(&mut self) {
        let remaining = self.alive.fetch_sub(1, Ordering::AcqRel).saturating_sub(1);
        if self.failed && !self.fe_cancel.is_cancelled() && remaining == 0 {
            self.all_frontends_down.store(true, Ordering::Release);
            self.stop_ingress.cancel();
        }
        // Strictly release the channel guard AFTER publishing `all_frontends_down`.
        drop(self.tx_guard.take());
    }
}

/// Runs multi-frontend ingress fan-in with 3-phase graceful shutdown:
/// 1. stop ingress (`serve_cancel`),
/// 2. drain queued messages up to `drain_wait` while `handler_cancel` remains live,
/// 3. settle in-flight handlers up to `handler_grace`, then cancel handlers and wait one
///    final bounded `handler_grace`.
pub async fn serve<M, S, H, Fut>(
    cancel: CancelSignal,
    sources: Vec<S>,
    handle: H,
    cfg: ServeConfig,
) -> Result<(), ServeError>
where
    M: Send + 'static,
    S: ServeSource<M> + 'static,
    H: Fn(CancelSignal, M) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    if sources.is_empty() {
        return Err(ServeError::NoFrontends("empty source list".into()));
    }
    let mut seen = HashSet::with_capacity(sources.len());
    for s in &sources {
        let name = s.name();
        if name.is_empty() {
            return Err(ServeError::NoFrontends("frontend with empty name".into()));
        }
        if !seen.insert(name.to_owned()) {
            return Err(ServeError::NoFrontends(format!(
                "duplicate frontend name {name:?}"
            )));
        }
    }
    let cfg = cfg.with_defaults();

    // Separate cancellation domains: `serve_cancel` stops frontends while `handler_cancel`
    // stays live through drain and first settlement grace.
    let (stop_ingress, serve_cancel) = cancel.child();
    let stop_ingress = Arc::new(stop_ingress);
    let _stop_ingress_guard = CancelOnDrop(Arc::clone(&stop_ingress));

    let (cancel_handlers, handler_cancel) = CancelSource::new();
    let cancel_handlers = Arc::new(cancel_handlers);
    let _cancel_handlers_guard = CancelOnDrop(Arc::clone(&cancel_handlers));

    let (tx, mut rx) = mpsc::channel::<M>(cfg.queue_depth);
    let alive = Arc::new(AtomicUsize::new(sources.len()));
    let all_frontends_down = Arc::new(AtomicBool::new(false));

    for source in sources {
        let fe_tx = tx.clone();
        let tx_guard = tx.clone();
        let fe_cancel = serve_cancel.clone();
        let alive_ref = Arc::clone(&alive);
        let down_ref = Arc::clone(&all_frontends_down);
        let stop_ref = Arc::clone(&stop_ingress);
        tokio::spawn(async move {
            let mut guard = FrontendExitGuard {
                name: source.name().to_owned(),
                alive: alive_ref,
                fe_cancel: fe_cancel.clone(),
                all_frontends_down: down_ref,
                stop_ingress: stop_ref,
                tx_guard: Some(tx_guard),
                // Default to failed=true so an unexpected panic is classified as a crash.
                failed: true,
            };
            let res = source.run(fe_cancel, fe_tx).await;
            guard.record(res);
            // `guard` drops here: updates alive/all_frontends_down/stop_ingress BEFORE dropping tx_guard.
        });
    }
    // Drop the coordinator's sender so `rx.recv()` yields `None` once every frontend exits.
    drop(tx);

    let handle = Arc::new(handle);
    let (done_tx, mut done_rx) = mpsc::channel::<()>(1);

    let dispatch =
        |msg: M, handle: &Arc<H>, handler_cancel: &CancelSignal, done_tx: &mpsc::Sender<()>| {
            let h = Arc::clone(handle);
            let hc = handler_cancel.clone();
            let token = done_tx.clone();
            tokio::spawn(async move {
                let _token = token;
                h(hc, msg).await;
            });
        };

    // Steady state: pump messages until channel closes or shutdown begins.
    let mut rx_closed = false;
    loop {
        tokio::select! {
            item = rx.recv() => match item {
                Some(msg) => dispatch(msg, &handle, &handler_cancel, &done_tx),
                None => {
                    rx_closed = true;
                    break;
                }
            },
            () = serve_cancel.cancelled() => break,
        }
    }

    // Phase 1: ensure ingress is stopped.
    stop_ingress.cancel();

    // Phase 2: drain queued & late-arriving messages up to `drain_wait` (skip if rx already closed).
    if !rx_closed {
        let mut drain_deadline = pin!(tokio::time::sleep(cfg.drain_wait));
        loop {
            tokio::select! {
                biased;
                () = &mut drain_deadline => {
                    drop(done_tx);
                    cancel_handlers.cancel();
                    let _ = tokio::time::timeout(cfg.handler_grace, done_rx.recv()).await;
                    return Err(incomplete_err(&all_frontends_down));
                }
                item = rx.recv() => match item {
                    Some(msg) => dispatch(msg, &handle, &handler_cancel, &done_tx),
                    None => break,
                }
            }
        }
    }

    // Phase 3: queue is provably empty; settle in-flight handlers with bounded grace.
    drop(done_tx);
    if tokio::time::timeout(cfg.handler_grace, done_rx.recv())
        .await
        .is_ok()
    {
        if all_frontends_down.load(Ordering::Acquire) {
            return Err(ServeError::FrontendsDown);
        }
        return Ok(());
    }

    cancel_handlers.cancel();
    let _ = tokio::time::timeout(cfg.handler_grace, done_rx.recv()).await;
    Err(incomplete_err(&all_frontends_down))
}

fn incomplete_err(all_frontends_down: &AtomicBool) -> ServeError {
    if all_frontends_down.load(Ordering::Acquire) {
        ServeError::FrontendsDownAndDrainIncomplete
    } else {
        ServeError::DrainIncomplete
    }
}
