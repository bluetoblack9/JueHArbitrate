//! Zero-daemon time-axis orchestration: cron schedules, job store, cross-process locks,
//! run records, env overlays, triggers, GC, notifications, and tick execution.

pub mod env;
mod feishu_bot;
pub mod flock;
pub mod gc;
pub mod job;
pub mod notify;
pub mod run;
pub mod schedule;
pub mod store;
pub mod subprocess;
pub mod tick;
pub mod trigger;
pub mod webhook;

use std::fmt;
use std::io;

use self::tick::TickResult;

/// Unified error type for routines scheduling, storage, and execution.
#[derive(Debug)]
pub enum RoutineError {
    InvalidSchedule(String),
    InvalidJob(String),
    JobNotFound(String),
    JobExists(String),
    CorruptStore { line: usize, reason: String },
    Env(String),
    Cancelled { partial: TickResult },
    Io(io::Error),
    Other(String),
}

impl fmt::Display for RoutineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSchedule(msg) => f.write_str(msg),
            Self::InvalidJob(msg) => f.write_str(msg),
            Self::JobNotFound(name) => write!(f, "routines: job not found: {name}"),
            Self::JobExists(name) => {
                write!(
                    f,
                    "routines: job already exists (use force to overwrite): {name}"
                )
            }
            Self::CorruptStore { line, reason } => {
                write!(f, "routines: corrupt jobs.jsonl line {line}: {reason}")
            }
            Self::Env(msg) => f.write_str(msg),
            Self::Cancelled { .. } => f.write_str("routines: tick cancelled"),
            Self::Io(err) => write!(f, "routines: io: {err}"),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for RoutineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for RoutineError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}
