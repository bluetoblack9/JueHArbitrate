//! In-memory fake frontend used by `--frontend=fake` and automated control-plane tests.

use crate::controlplane::frontend::{BoxFuture, ConvID, Frontend, FrontendError, Inbound, Reply};
use arbitrate_tools::cancel::CancelSignal;
use std::io::Write;
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, mpsc};

/// Type-erased writer used when `FakeFrontend` echoes replies to a stream.
pub type SharedLineWriter = Arc<Mutex<Box<dyn Write + Send>>>;

/// In-memory `Frontend` with an eagerly initialized inbound queue and recorded replies.
///
/// Terminal output is disabled by default so `--frontend=fake` stays silent unless
/// explicitly configured via [`FakeFrontend::with_writer`].
pub struct FakeFrontend {
    name: String,
    push_tx: mpsc::UnboundedSender<Inbound>,
    push_rx: AsyncMutex<mpsc::UnboundedReceiver<Inbound>>,
    sent: Mutex<Vec<(ConvID, Reply)>>,
    writer: Option<SharedLineWriter>,
}

impl Default for FakeFrontend {
    fn default() -> Self {
        Self::new("fake")
    }
}

impl FakeFrontend {
    /// Creates a silent `FakeFrontend`. An empty `name` defaults to `"fake"`.
    pub fn new(name: impl Into<String>) -> Self {
        let raw = name.into();
        let name = if raw.is_empty() {
            "fake".to_owned()
        } else {
            raw
        };
        let (push_tx, push_rx) = mpsc::unbounded_channel();
        Self {
            name,
            push_tx,
            push_rx: AsyncMutex::new(push_rx),
            sent: Mutex::new(Vec::new()),
            writer: None,
        }
    }

    /// Enables echoing each delivered reply as `[{conv}] {text}\n` to `writer`.
    pub fn with_writer(mut self, writer: SharedLineWriter) -> Self {
        self.writer = Some(writer);
        self
    }

    /// Enqueues an inbound message to be forwarded by [`Frontend::run`].
    ///
    /// Safe to call before or while `run()` is executing.
    pub fn push(&self, msg: Inbound) -> Result<(), String> {
        self.push_tx
            .send(msg)
            .map_err(|_| format!("fake frontend {:?} queue closed", self.name))
    }

    /// Returns a snapshot of all replies delivered via [`Frontend::send`], in arrival order.
    pub fn sent(&self) -> Vec<(ConvID, Reply)> {
        self.sent.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Clears the recorded reply list.
    pub fn clear_sent(&self) {
        self.sent.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

impl Frontend for FakeFrontend {
    fn name(&self) -> &str {
        &self.name
    }

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<Inbound>,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            let mut rx = self.push_rx.lock().await;
            loop {
                let msg = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Ok(()),
                    item = rx.recv() => match item {
                        Some(msg) => msg,
                        None => return Ok(()),
                    },
                };
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Ok(()),
                    res = inbound.send(msg) => {
                        if res.is_err() {
                            return Ok(());
                        }
                    }
                }
            }
        })
    }

    fn send<'a>(
        &'a self,
        _cancel: CancelSignal,
        conv: &'a ConvID,
        reply: Reply,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            if let Some(writer) = &self.writer {
                let mut guard = writer.lock().unwrap_or_else(|e| e.into_inner());
                let _ = writeln!(guard, "[{conv}] {}", reply.text);
                let _ = guard.flush();
            }
            self.sent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((conv.clone(), reply));
            Ok(())
        })
    }
}
