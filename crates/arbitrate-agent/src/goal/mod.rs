//! Bounded iteration toward a condition in a single agent conversation.

mod judge;
mod worker;

use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use std::{fmt, future::Future, time::Duration};

pub use judge::DeepSeekJudge;
pub use worker::AgentWorker;

const DEFAULT_MAX_TURNS: isize = 25;
const DEFAULT_STALL_LIMIT: isize = 3;

/// Limits for the outer goal loop. The worker has its own internal turn limit.
#[derive(Clone, Copy, Debug, Default)]
pub struct Caps {
    pub max_turns: isize,
    pub stall_limit: isize,
    pub token_budget: i64,
    pub timeout: Duration,
}

impl Caps {
    pub fn with_defaults(mut self) -> Self {
        if self.max_turns <= 0 {
            self.max_turns = DEFAULT_MAX_TURNS;
        }
        if self.stall_limit <= 0 {
            self.stall_limit = DEFAULT_STALL_LIMIT;
        }
        self
    }
}

/// Observable result of one complete worker invocation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnResult {
    pub text: String,
    pub tool_calls: usize,
    pub tokens: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub met: bool,
    pub reason: String,
    pub hint: String,
}

/// Work is scoped to `cancel`. The caller awaits the worker through cancellation.
pub trait Worker: Send + Sync {
    fn run_turn(
        &self,
        directive: &str,
        cancel: &CancelSignal,
    ) -> impl Future<Output = Result<TurnResult, String>> + Send;
}

pub trait Judge: Send + Sync {
    fn judge(
        &self,
        condition: &str,
        last: &TurnResult,
        cancel: &CancelSignal,
    ) -> impl Future<Output = Result<Verdict, String>> + Send;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    Met,
    MaxTurns,
    Timeout,
    Stalled,
    TokenBudget,
    Canceled,
    Error,
}

impl StopReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Met => "met",
            Self::MaxTurns => "max_turns",
            Self::Timeout => "timeout",
            Self::Stalled => "stalled",
            Self::TokenBudget => "token_budget",
            Self::Canceled => "canceled",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for StopReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnLog {
    pub turn: usize,
    pub tool_calls: usize,
    pub tokens: i64,
    pub met: bool,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub condition: String,
    pub met: bool,
    pub stop: StopReason,
    pub turns: usize,
    pub tokens: i64,
    pub reason: String,
    pub trace: Vec<TurnLog>,
}

pub struct Driver<W, J> {
    worker: W,
    judge: J,
    caps: Caps,
}

impl<W: Worker, J: Judge> Driver<W, J> {
    pub fn new(worker: W, judge: J, caps: Caps) -> Self {
        Self {
            worker,
            judge,
            caps: caps.with_defaults(),
        }
    }

    pub async fn run(
        &self,
        condition: &str,
        parent: &CancelSignal,
        on_turn: impl FnMut(&TurnLog),
    ) -> Report {
        let (deadline, cancel) = parent.child();
        let run = self.run_turns(condition, &cancel, &deadline, on_turn);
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
            report = &mut run => report,
        }
    }

    async fn run_turns(
        &self,
        condition: &str,
        cancel: &CancelSignal,
        deadline: &CancelSource,
        mut on_turn: impl FnMut(&TurnLog),
    ) -> Report {
        let mut report = Report {
            condition: condition.into(),
            met: false,
            stop: StopReason::MaxTurns,
            turns: 0,
            tokens: 0,
            reason: String::new(),
            trace: Vec::new(),
        };
        let canceled = || {
            if cancel.is_cancelled() {
                Some(if deadline.is_cancelled() {
                    StopReason::Timeout
                } else {
                    StopReason::Canceled
                })
            } else {
                None
            }
        };
        let mut directive = condition.to_owned();
        let mut stalls = 0;
        for turn in 1..=self.caps.max_turns as usize {
            if let Some(stop) = canceled() {
                report.stop = stop;
                return report;
            }
            let result = match self.worker.run_turn(&directive, cancel).await {
                Ok(result) => result,
                Err(error) => {
                    if let Some(stop) = canceled() {
                        report.stop = stop;
                    } else {
                        report.stop = StopReason::Error;
                        report.turns = turn;
                        report.reason = error;
                    }
                    return report;
                }
            };
            report.turns = turn;
            report.tokens = report.tokens.saturating_add(result.tokens);
            let verdict = match self.judge.judge(condition, &result, cancel).await {
                Ok(verdict) => verdict,
                Err(error) => Verdict {
                    reason: format!("judge error: {error}"),
                    ..Verdict::default()
                },
            };
            let log = TurnLog {
                turn,
                tool_calls: result.tool_calls,
                tokens: result.tokens,
                met: verdict.met,
                reason: verdict.reason.clone(),
            };
            on_turn(&log);
            report.trace.push(log);

            stalls = if result.tool_calls == 0 {
                stalls + 1
            } else {
                0
            };
            let stop = if verdict.met {
                Some(StopReason::Met)
            } else if self.caps.token_budget > 0 && report.tokens >= self.caps.token_budget {
                Some(StopReason::TokenBudget)
            } else if stalls >= self.caps.stall_limit {
                Some(StopReason::Stalled)
            } else {
                None
            };
            if let Some(stop) = stop {
                report.met = verdict.met;
                report.stop = stop;
                report.reason = verdict.reason;
                return report;
            }
            directive = continuation(condition, &verdict);
        }
        report
    }
}

/// Builds the next appended user directive for either the CLI or TUI loop.
pub fn continuation(condition: &str, verdict: &Verdict) -> String {
    let mut directive = format!("The goal is NOT yet met: {condition}");
    if !verdict.reason.is_empty() {
        directive.push_str("\nWhy not: ");
        directive.push_str(&verdict.reason);
    }
    if !verdict.hint.is_empty() {
        directive.push_str("\nNext step: ");
        directive.push_str(&verdict.hint);
    }
    directive.push_str("\nKeep working toward the goal.");
    directive
}
