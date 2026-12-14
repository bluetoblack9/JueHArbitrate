//! Fallback process-tree implementation for non-Unix, non-Windows targets.

use std::sync::Arc;
use tokio::sync::watch;

use super::{BgJobError, Job, SpawnError, SpawnSpec};

#[derive(Debug)]
pub struct PipeReader;

impl PipeReader {
    pub(super) async fn consume(self, _capture: impl FnMut(&[u8])) -> std::io::Result<()> {
        Ok(())
    }

    pub(super) async fn pump_to_job(self, _job: Arc<Job>, _stop_rx: watch::Receiver<bool>) {}
}

#[derive(Debug)]
pub struct ProcessTree;

impl ProcessTree {
    pub fn spawn(_spec: &SpawnSpec) -> Result<Self, SpawnError> {
        Err(SpawnError {
            message: "process tree spawning is unsupported on this platform".into(),
            uncleaned: None,
        })
    }

    pub(super) fn spawn_with_overrides(
        spec: &SpawnSpec,
        _env_overrides: &[(String, String)],
    ) -> Result<Self, SpawnError> {
        Self::spawn(spec)
    }

    pub fn take_stdout(&mut self) -> Option<PipeReader> {
        None
    }

    pub fn take_stderr(&mut self) -> Option<PipeReader> {
        None
    }

    pub async fn wait_leader_exit(&mut self) -> Result<i32, BgJobError> {
        Ok(0)
    }

    pub async fn terminate_and_verify_reap(&mut self) -> Result<(), String> {
        Ok(())
    }
}
