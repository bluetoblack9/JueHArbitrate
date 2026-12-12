use arbitrate_deepseek::Error;
use tokio::{sync::watch, task::JoinHandle};

use crate::cancel::ExecContext;
use crate::registry::{ToolError, truncate_args};

/// Keeps the provider watch channel live for the complete request, including
/// consumption of the stream receiver. Dropping a tool call tears down the bridge.
pub(super) struct RequestCancel {
    sender: watch::Sender<bool>,
    forwarder: Option<JoinHandle<()>>,
}

impl RequestCancel {
    pub(super) fn new(ctx: &ExecContext) -> Self {
        let (sender, _) = watch::channel(ctx.is_cancelled());
        let forwarder = ctx.cancel().cloned().map(|cancel| {
            let sender = sender.clone();
            tokio::spawn(async move {
                cancel.cancelled().await;
                sender.send_replace(true);
            })
        });
        Self { sender, forwarder }
    }

    pub(super) fn receiver(&self) -> watch::Receiver<bool> {
        self.sender.subscribe()
    }
}

impl Drop for RequestCancel {
    fn drop(&mut self) {
        self.sender.send_replace(true);
        if let Some(forwarder) = &self.forwarder {
            forwarder.abort();
        }
    }
}

pub(super) fn provider_error(ctx: &ExecContext, name: &str, error: Error) -> ToolError {
    if ctx.is_cancelled() || matches!(error, Error::Cancelled) {
        return ToolError::Cancelled(name.into());
    }
    ToolError::Execution(format!(
        "{name}: {}",
        truncate_args(&error.to_string(), 512)
    ))
}
