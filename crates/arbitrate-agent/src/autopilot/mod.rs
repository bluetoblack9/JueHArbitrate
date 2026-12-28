//! Bounded execution of independent tasks in isolated worktrees.

mod decompose;
pub mod fleet;
pub mod guard;
mod report;

use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use std::{collections::HashMap, future::Future, path::PathBuf, sync::Arc, time::Duration};
use tokio::task::JoinSet;

pub use decompose::DeepSeekDecomposer;
pub use report::Report;

pub const DEFAULT_MAX_TASKS: usize = 8;
pub const DEFAULT_MAX_CONCURRENT: usize = 8;

#[derive(Clone, Copy, Debug, Default)]
pub struct Caps {
    pub max_tasks: usize,
    pub max_concurrent: usize,
    pub timeout: Duration,
}

impl Caps {
    pub fn with_defaults(mut self) -> Self {
        if self.max_tasks == 0 {
            self.max_tasks = DEFAULT_MAX_TASKS;
        }
        if self.max_concurrent == 0 {
            self.max_concurrent = DEFAULT_MAX_CONCURRENT;
        }
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub prompt: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    Done,
    #[default]
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub task: Task,
    pub status: Status,
    pub summary: String,
    pub worktree: Option<PathBuf>,
    pub commit: String,
    pub tokens: i64,
    pub cost_usd: f64,
    pub files: usize,
    pub insertions: usize,
    pub deletions: usize,
}

impl Outcome {
    pub fn failed(task: Task, summary: impl Into<String>) -> Self {
        Self {
            task,
            summary: summary.into(),
            ..Self::default()
        }
    }
}

/// Decomposes a goal with an independent request that can be dropped on cancellation.
pub trait Decomposer: Send + Sync {
    fn decompose(
        &self,
        goal: &str,
        max: usize,
        cancel: &CancelSignal,
    ) -> impl Future<Output = Result<Vec<Task>, String>> + Send;
}

/// Runs one task and finishes its cleanup before returning, including after cancellation.
pub trait Fleet: Send + Sync + 'static {
    fn run(&self, task: Task, cancel: &CancelSignal) -> impl Future<Output = Outcome> + Send;
}

pub struct Driver<D, F> {
    decomposer: D,
    fleet: Arc<F>,
    caps: Caps,
}

impl<D: Decomposer, F: Fleet> Driver<D, F> {
    pub fn new(decomposer: D, fleet: F, caps: Caps) -> Self {
        Self {
            decomposer,
            fleet: Arc::new(fleet),
            caps: caps.with_defaults(),
        }
    }

    pub async fn run(&self, goal: &str, parent: &CancelSignal) -> Result<Report, String> {
        let (deadline, cancel) = parent.child();
        let run = self.run_tasks(goal, &deadline, &cancel);
        if self.caps.timeout.is_zero() {
            return run.await;
        }
        tokio::pin!(run);
        tokio::select! {
            biased;
            () = parent.cancelled() => run.await,
            () = tokio::time::sleep(self.caps.timeout) => {
                deadline.cancel();
                run.await
            }
            result = &mut run => result,
        }
    }

    async fn run_tasks(
        &self,
        goal: &str,
        deadline: &CancelSource,
        cancel: &CancelSignal,
    ) -> Result<Report, String> {
        let mut tasks = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(format!("decompose: {}", cancel_reason(deadline))),
            tasks = self.decomposer.decompose(goal, self.caps.max_tasks, cancel) => {
                tasks.map_err(|error| format!("decompose: {error}"))?
            }
        };
        tasks.truncate(self.caps.max_tasks);
        let outcomes = self.fan_out(tasks, deadline, cancel).await;
        Ok(Report::from_outcomes(goal, outcomes))
    }

    async fn fan_out(
        &self,
        tasks: Vec<Task>,
        deadline: &CancelSource,
        cancel: &CancelSignal,
    ) -> Vec<Outcome> {
        let mut jobs = JoinSet::new();
        let mut indices = HashMap::new();
        let mut outcomes = vec![None; tasks.len()];
        let mut next = 0;
        loop {
            while next < tasks.len()
                && jobs.len() < self.caps.max_concurrent
                && !cancel.is_cancelled()
            {
                let fleet = self.fleet.clone();
                let task = tasks[next].clone();
                let cancel = cancel.clone();
                let job = jobs.spawn(async move {
                    if cancel.is_cancelled() {
                        return Outcome::failed(task, "autopilot canceled before starting task");
                    }
                    fleet.run(task, &cancel).await
                });
                indices.insert(job.id(), next);
                next += 1;
            }
            let Some(result) = jobs.join_next_with_id().await else {
                break;
            };
            match result {
                Ok((id, mut outcome)) => {
                    let index = indices.remove(&id).expect("index for joined task");
                    outcome.task = tasks[index].clone();
                    outcomes[index] = Some(outcome);
                }
                Err(error) => {
                    let index = indices.remove(&error.id()).expect("index for failed task");
                    let summary = if error.is_panic() {
                        format!("panic: {error}")
                    } else {
                        error.to_string()
                    };
                    outcomes[index] = Some(Outcome::failed(tasks[index].clone(), summary));
                }
            }
        }

        outcomes
            .into_iter()
            .zip(tasks)
            .map(|(outcome, task)| {
                outcome.unwrap_or_else(|| Outcome::failed(task, cancel_reason(deadline)))
            })
            .collect()
    }
}

fn cancel_reason(deadline: &CancelSource) -> &'static str {
    if deadline.is_cancelled() {
        "autopilot timed out"
    } else {
        "autopilot canceled"
    }
}
