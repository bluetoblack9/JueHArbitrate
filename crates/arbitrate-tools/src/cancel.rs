//! Lightweight cooperative cancellation and shared tool execution context.

use std::sync::Arc;

use tokio::sync::watch;

use crate::permission::{Policy, Workflow};

/// Producer handle for cooperative cancellation.
#[derive(Debug)]
pub struct CancelSource {
    tx: watch::Sender<bool>,
}

/// Cloneable receiver handle observed by tools and runtimes.
#[derive(Debug, Clone)]
pub struct CancelSignal {
    rx: watch::Receiver<bool>,
    parent: Option<Arc<CancelSignal>>,
}

impl CancelSource {
    /// Creates a linked `(CancelSource, CancelSignal)` pair starting uncancelled.
    pub fn new() -> (Self, CancelSignal) {
        let (tx, rx) = watch::channel(false);
        (Self { tx }, CancelSignal { rx, parent: None })
    }

    /// Triggers cancellation across all current and future signals created from this source.
    pub fn cancel(&self) {
        self.tx.send_replace(true);
    }

    /// Reports whether cancellation has already been requested.
    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }

    /// Creates another [`CancelSignal`] observing this source.
    pub fn signal(&self) -> CancelSignal {
        CancelSignal {
            rx: self.tx.subscribe(),
            parent: None,
        }
    }
}

impl CancelSignal {
    /// The returned signal observes both the local source and this parent.
    /// A synchronous commit check must see parent cancellation even when the
    /// current task has not yielded since the caller requested cancellation.
    pub fn child(&self) -> (CancelSource, Self) {
        let (source, mut signal) = CancelSource::new();
        signal.parent = Some(Arc::new(self.clone()));
        (source, signal)
    }

    /// Reports whether cancellation has already been requested.
    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow() || self.parent.as_ref().is_some_and(|p| p.is_cancelled())
    }

    /// Resolves once [`CancelSource::cancel`] has been called.
    ///
    /// Dropping the [`CancelSource`] without cancelling never triggers a false
    /// cancellation; this future remains pending instead.
    pub async fn cancelled(&self) {
        if let Some(parent) = &self.parent {
            tokio::select! {
                () = self.local_cancelled() => {}
                () = Box::pin(parent.cancelled()) => {}
            }
        } else {
            self.local_cancelled().await;
        }
    }

    async fn local_cancelled(&self) {
        let mut rx = self.rx.clone();
        if *rx.borrow_and_update() {
            return;
        }
        loop {
            match rx.changed().await {
                Ok(()) => {
                    if *rx.borrow_and_update() {
                        return;
                    }
                }
                Err(_) => {
                    if *rx.borrow() {
                        return;
                    }
                    std::future::pending::<()>().await;
                }
            }
        }
    }
}

/// Shared execution context passed through `Registry` into every tool call.
///
/// Binds a single session [`Policy`] together with an optional [`CancelSignal`]
/// so dispatch and tool implementations never diverge on policy state.
#[derive(Debug, Clone)]
pub struct ExecContext {
    policy: Arc<Policy>,
    cancel: Option<CancelSignal>,
    call_cancel: Option<CancelSignal>,
}

impl ExecContext {
    /// Creates an execution context bound to `policy` without cancellation.
    pub fn new(policy: Arc<Policy>) -> Self {
        Self {
            policy,
            cancel: None,
            call_cancel: None,
        }
    }

    /// Creates an execution context bound to `policy` and `cancel`.
    pub fn with_cancel(policy: Arc<Policy>, cancel: CancelSignal) -> Self {
        Self {
            policy,
            cancel: Some(cancel),
            call_cancel: None,
        }
    }

    pub(crate) fn with_call_cancel(mut self, signal: CancelSignal) -> Self {
        self.call_cancel = Some(signal);
        self
    }

    /// Returns the shared session [`Policy`].
    pub fn policy(&self) -> &Arc<Policy> {
        &self.policy
    }

    /// Returns the current [`Workflow`] from the bound policy.
    pub fn workflow(&self) -> Workflow {
        self.policy.workflow()
    }

    /// Returns the optional [`CancelSignal`].
    pub fn cancel(&self) -> Option<&CancelSignal> {
        self.cancel.as_ref()
    }

    /// Reports whether cancellation has been requested on this context.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(CancelSignal::is_cancelled)
            || self
                .call_cancel
                .as_ref()
                .is_some_and(CancelSignal::is_cancelled)
    }

    /// Waits for either the inherited or per-call cancellation signal.
    pub async fn cancelled(&self) {
        async fn wait(signal: Option<&CancelSignal>) {
            match signal {
                Some(signal) => signal.cancelled().await,
                None => std::future::pending().await,
            }
        }
        tokio::select! {
            () = wait(self.cancel.as_ref()) => {}
            () = wait(self.call_cancel.as_ref()) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_flows_down_only_and_wakes_waiters() {
        let (root, parent) = CancelSource::new();
        let (first, a) = parent.child();
        let (_second, b) = parent.child();
        let (_third, nested) = b.child();
        first.cancel();
        assert!(a.is_cancelled());
        assert!(!parent.is_cancelled() && !b.is_cancelled());
        let waiter = tokio::spawn(async move { nested.cancelled().await });
        tokio::task::yield_now().await;
        root.cancel();
        assert!(b.is_cancelled());
        tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn cancel_without_subscribers_persists_for_future_signals() {
        let (src, initial_sig) = CancelSource::new();
        // Drop the only receiver before cancelling so watch receiver_count() == 0.
        drop(initial_sig);

        src.cancel();
        assert!(src.is_cancelled());

        // Later subscribers must still observe the persisted cancelled state.
        let late_sig = src.signal();
        assert!(late_sig.is_cancelled());
        tokio::time::timeout(std::time::Duration::from_secs(1), late_sig.cancelled())
            .await
            .expect("late subscriber must resolve immediately");
    }
}
