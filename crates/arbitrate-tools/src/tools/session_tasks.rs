use std::future::Future;

use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
};

use crate::cancel::{CancelSource, ExecContext};
use crate::registry::ToolError;

#[derive(Default)]
struct Tasks {
    closed: bool,
    running: usize,
    undelivered: Vec<String>,
}

/// Holds tool effects through completion even if their waiter is dropped.
pub(super) struct SessionTasks {
    state: watch::Sender<Tasks>,
    closing: CancelSource,
}

impl Default for SessionTasks {
    fn default() -> Self {
        let (closing, _) = CancelSource::new();
        Self {
            state: watch::Sender::default(),
            closing,
        }
    }
}

// An abandoned receiver can drop either before or after the worker sends its
// result. Keep the report with the result until the caller accepts it.
struct Receipt {
    state: watch::Sender<Tasks>,
    report: Option<String>,
}

impl Drop for Receipt {
    fn drop(&mut self) {
        if let Some(report) = self.report.take() {
            self.state
                .send_modify(|tasks| tasks.undelivered.push(report));
        }
    }
}

struct CancelOnDrop(CancelSource);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl SessionTasks {
    pub(super) async fn run<T: Send + 'static>(
        &self,
        tool: &'static str,
        ctx: &ExecContext,
        operation: impl FnOnce(&ExecContext) -> Result<T, ToolError> + Send + 'static,
        success: impl FnOnce(&T) -> String + Send + 'static,
    ) -> Result<T, ToolError> {
        self.track(
            tool,
            ctx,
            |ctx| tokio::task::spawn_blocking(move || operation(&ctx)),
            success,
        )
        .await
    }

    pub(super) async fn run_async<
        T: Send + 'static,
        F: Future<Output = Result<T, ToolError>> + Send + 'static,
    >(
        &self,
        tool: &'static str,
        ctx: &ExecContext,
        operation: impl FnOnce(ExecContext) -> F,
        success: impl FnOnce(&T) -> String + Send + 'static,
    ) -> Result<T, ToolError> {
        self.track(tool, ctx, |ctx| tokio::spawn(operation(ctx)), success)
            .await
    }

    async fn track<T: Send + 'static>(
        &self,
        tool: &'static str,
        ctx: &ExecContext,
        spawn: impl FnOnce(ExecContext) -> JoinHandle<Result<T, ToolError>>,
        success: impl FnOnce(&T) -> String + Send + 'static,
    ) -> Result<T, ToolError> {
        let started = self.state.send_if_modified(|tasks| {
            if tasks.closed {
                return false;
            }
            tasks.running += 1;
            true
        });
        if !started {
            return Err(ToolError::Cancelled(format!("{tool}: session is closing")));
        }
        let (cancel, signal) = self.closing.signal().child();
        let _cancel_on_drop = CancelOnDrop(cancel);
        let ctx = ctx.clone().with_call_cancel(signal);
        let state = self.state.clone();
        let (output, completed) = oneshot::channel();
        let worker = spawn(ctx);
        tokio::spawn(async move {
            let result = worker.await.unwrap_or_else(|error| {
                Err(ToolError::Execution(format!(
                    "{tool}: effect task failed: {error}"
                )))
            });
            let summary = match &result {
                Ok(value) => success(value),
                Err(error) => error.to_string(),
            };
            let receipt = Receipt {
                state: state.clone(),
                report: Some(format!("{tool}: {summary}")),
            };
            // Finish cleanup of an abandoned result before unblocking shutdown.
            drop(output.send((result, receipt)));
            state.send_modify(|tasks| tasks.running -= 1);
        });
        let (result, mut receipt) = completed.await.map_err(|error| {
            ToolError::Execution(format!("{tool}: could not recover task result: {error}"))
        })?;
        receipt.report = None;
        result
    }

    pub(super) async fn wait_idle(&self) {
        let mut changes = self.state.subscribe();
        changes
            .wait_for(|tasks| tasks.running == 0)
            .await
            .expect("session owns task state");
    }

    pub(super) async fn shutdown(&self) {
        self.state.send_if_modified(|tasks| {
            let changed = !tasks.closed;
            tasks.closed = true;
            changed
        });
        self.closing.cancel();
        let mut changes = self.state.subscribe();
        changes
            .wait_for(|tasks| tasks.running == 0)
            .await
            .expect("session owns task state");
    }

    pub(super) fn take_reports(&self) -> Vec<String> {
        let mut undelivered = Vec::new();
        self.state.send_if_modified(|tasks| {
            std::mem::swap(&mut undelivered, &mut tasks.undelivered);
            !undelivered.is_empty()
        });
        undelivered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission::{Policy, Preference};
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test]
    async fn dropped_waiter_still_reports_actual_result_at_shutdown() {
        let tasks = Arc::new(SessionTasks::default());
        let policy = Policy::new(std::env::current_dir().unwrap(), Preference::Deny).unwrap();
        let ctx = ExecContext::new(Arc::new(policy));
        let (started, began) = oneshot::channel();
        let (release, released) = oneshot::channel();
        let waiter = tokio::spawn({
            let tasks = tasks.clone();
            async move {
                tasks
                    .run(
                        "fixture",
                        &ctx,
                        move |ctx| {
                            assert!(!ctx.is_cancelled());
                            started.send(()).unwrap();
                            released.blocking_recv().unwrap();
                            assert!(ctx.is_cancelled());
                            Ok("committed")
                        },
                        |outcome| outcome.to_string(),
                    )
                    .await
            }
        });
        began.await.unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        let mut shutdown = Box::pin(tasks.shutdown());
        assert!(
            tokio::time::timeout(Duration::ZERO, &mut shutdown)
                .await
                .is_err()
        );
        release.send(()).unwrap();
        shutdown.await;
        assert_eq!(tasks.take_reports(), ["fixture: committed"]);
    }
}
