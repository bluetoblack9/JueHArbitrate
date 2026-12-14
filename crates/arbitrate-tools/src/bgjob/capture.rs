//! Bounded, separately captured output from an owned foreground process tree.

use std::future::pending;
use std::io;
use std::pin::pin;
use std::time::Duration;

use crate::cancel::{CancelSignal, CancelSource};

use super::{
    DESCENDANT_EXIT_TIMEOUT, POST_KILL_PIPE_DRAIN_GRACE, PipeReader, ProcessTree, SpawnSpec,
};

const CAPTURE_BYTES: usize = 64 * 1024;
const CLEANUP_BUDGET: Duration =
    Duration::from_millis(DESCENDANT_EXIT_TIMEOUT.as_millis() as u64 * 3);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureStatus {
    Exited(i32),
    TimedOut,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct CapturedOutput {
    pub status: CaptureStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub cleanup_error: Option<String>,
}

impl CapturedOutput {
    fn new(status: CaptureStatus) -> Self {
        Self {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
            cleanup_error: None,
        }
    }
}

/// Runs one literal command with EOF on stdin. Retains the first 64 KiB of
/// each output stream and continues draining until exit, cancellation, or deadline.
/// The process owner continues cleanup if its caller drops the awaiting future.
pub async fn capture_process(
    spec: SpawnSpec,
    env_overrides: Vec<(String, String)>,
    timeout: Duration,
    cancel: Option<CancelSignal>,
) -> CapturedOutput {
    let (producer, caller_dropped) = CancelSource::new();
    struct CancelOnDrop(CancelSource);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    let _cancel_on_drop = CancelOnDrop(producer);
    let task = tokio::spawn(run(spec, env_overrides, timeout, cancel, caller_dropped));
    task.await.unwrap_or_else(|err| {
        CapturedOutput::new(CaptureStatus::Failed(format!(
            "process owner failed: {err}"
        )))
    })
}

async fn run(
    spec: SpawnSpec,
    env_overrides: Vec<(String, String)>,
    timeout: Duration,
    cancel: Option<CancelSignal>,
    caller_dropped: CancelSignal,
) -> CapturedOutput {
    if cancel.as_ref().is_some_and(CancelSignal::is_cancelled) || caller_dropped.is_cancelled() {
        return CapturedOutput::new(CaptureStatus::Cancelled);
    }
    if !valid_launch(&spec, &env_overrides) {
        return CapturedOutput::new(CaptureStatus::Failed(
            "invalid process argument or environment variable".into(),
        ));
    }
    let deadline = tokio::time::sleep(timeout);
    let mut deadline = pin!(deadline);
    let mut tree = match ProcessTree::spawn_with_overrides(&spec, &env_overrides) {
        Ok(tree) => tree,
        Err(error) => {
            let mut output = CapturedOutput::new(CaptureStatus::Failed(error.message));
            if let Some(mut tree) = error.uncleaned {
                output.cleanup_error = cleanup_tree(&mut tree).await.err();
            }
            return output;
        }
    };
    let tree_stdout = tree.take_stdout();
    let tree_stderr = tree.take_stderr();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let (status, cleanup_error) = {
        let drain = async {
            tokio::try_join!(
                capture(tree_stdout, &mut stdout),
                capture(tree_stderr, &mut stderr),
            )
            .map(|_| ())
        };
        let mut drain = pin!(drain);
        let mut drained = false;

        let status = tokio::select! {
            biased;
            _ = cancelled(cancel.as_ref()) => CaptureStatus::Cancelled,
            _ = caller_dropped.cancelled() => CaptureStatus::Cancelled,
            _ = &mut deadline => CaptureStatus::TimedOut,
            status = async {
                let mut leader = pin!(tree.wait_leader_exit());
                let result = tokio::select! {
                    result = &mut leader => result,
                    result = &mut drain => {
                        drained = true;
                        if let Err(err) = result {
                            return CaptureStatus::Failed(format!("read process output: {err}"));
                        }
                        leader.await
                    }
                };
                if !drained && let Ok(result) = tokio::time::timeout(POST_KILL_PIPE_DRAIN_GRACE, &mut drain).await {
                    drained = true;
                    if let Err(err) = result {
                        return CaptureStatus::Failed(format!("read process output: {err}"));
                    }
                }
                match result {
                    Ok(code) => CaptureStatus::Exited(code),
                    Err(err) => CaptureStatus::Failed(err.to_string()),
                }
            } => status,
        };

        let (cleanup, finishing_pipes) = tokio::join!(cleanup_tree(&mut tree), async {
            if !drained {
                return tokio::time::timeout(POST_KILL_PIPE_DRAIN_GRACE, drain)
                    .await
                    .ok()
                    .and_then(Result::err);
            }
            None
        },);
        let cleanup_error = cleanup
            .err()
            .or_else(|| finishing_pipes.map(|err| format!("read process output: {err}")));
        (status, cleanup_error)
    };
    CapturedOutput {
        status,
        stdout,
        stderr,
        cleanup_error,
    }
}

async fn cleanup_tree(tree: &mut ProcessTree) -> Result<(), String> {
    tokio::time::timeout(CLEANUP_BUDGET, tree.terminate_and_verify_reap())
        .await
        .map_err(|_| format!("process cleanup exceeded {CLEANUP_BUDGET:?}"))?
}

async fn capture(pipe: Option<PipeReader>, output: &mut Vec<u8>) -> io::Result<()> {
    if let Some(pipe) = pipe {
        pipe.consume(|bytes| {
            let take = bytes.len().min(CAPTURE_BYTES.saturating_sub(output.len()));
            output.extend_from_slice(&bytes[..take]);
        })
        .await?;
    }
    Ok(())
}

async fn cancelled(cancel: Option<&CancelSignal>) {
    match cancel {
        Some(cancel) => cancel.cancelled().await,
        None => pending().await,
    }
}

fn valid_launch(spec: &SpawnSpec, overrides: &[(String, String)]) -> bool {
    let valid_env = |(key, value): &(String, String)| {
        !key.is_empty() && !key.contains(['=', '\0']) && !value.contains('\0')
    };
    !spec.program.as_os_str().as_encoded_bytes().contains(&0)
        && spec
            .cwd
            .as_ref()
            .is_none_or(|cwd| !cwd.as_os_str().as_encoded_bytes().contains(&0))
        && spec.args.iter().all(|arg| !arg.contains('\0'))
        && spec
            .env
            .as_ref()
            .is_none_or(|env| env.iter().all(valid_env))
        && overrides.iter().all(valid_env)
}
