//! Cron job model, validation, status/notify enums, and Rust v1 serialization.

use serde::{Deserialize, Serialize};

use super::RoutineError;
use super::schedule::Schedule;

/// Current Rust-native schema version for `jobs.jsonl` and `runs/<id>.jsonl`.
pub const SCHEMA_VERSION: u32 = 1;

/// Job / run terminal and initial lifecycle status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Scheduled,
    Completed,
    Failed,
    Killed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Killed => "killed",
        }
    }
}

/// Per-job OS notification policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyPolicy {
    #[default]
    Always,
    OnFailure,
    Never,
}

impl NotifyPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::OnFailure => "on_failure",
            Self::Never => "never",
        }
    }
}

/// Validates a job name (`^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$`).
pub fn validate_name(name: &str) -> Result<(), RoutineError> {
    if name.is_empty() {
        return Err(RoutineError::InvalidJob(
            "routines: job name required".into(),
        ));
    }
    let bytes = name.as_bytes();
    if bytes.len() > 64 {
        return Err(RoutineError::InvalidJob(format!(
            "routines: job name {name:?} invalid: must match ^[a-zA-Z0-9][a-zA-Z0-9_-]{{0,63}}$ (max 64 chars)"
        )));
    }
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(RoutineError::InvalidJob(format!(
            "routines: job name {name:?} invalid: must match ^[a-zA-Z0-9][a-zA-Z0-9_-]{{0,63}}$ (alnum + dash + underscore, starts alnum, max 64 chars)"
        )));
    }
    Ok(())
}

/// Validates a notification policy string (`""`, `"always"`, `"on_failure"`, `"never"`).
pub fn validate_notify(s: &str) -> Result<NotifyPolicy, RoutineError> {
    match s {
        "" | "always" => Ok(NotifyPolicy::Always),
        "on_failure" => Ok(NotifyPolicy::OnFailure),
        "never" => Ok(NotifyPolicy::Never),
        _ => Err(RoutineError::InvalidJob(format!(
            "routines: notify {s:?} invalid: must be always | on_failure | never"
        ))),
    }
}

/// In-memory and persisted representation of a scheduled cron job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub name: String,
    pub schedule: Schedule,
    pub prompt: String,
    pub project_root: String,
    pub created_at: i64,
    pub next_run_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub last_run_id: String,
    pub last_status: Status,
    pub last_error: String,
    pub max_runs: u32,
    pub run_count: u32,
    pub yolo: bool,
    pub notify: NotifyPolicy,
    pub autopilot: bool,
    pub goal: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct JobWire {
    schema_version: Option<u32>,
    name: String,
    schedule: String,
    prompt: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    project_root: String,
    #[serde(default)]
    created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_run_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_run_at: Option<i64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    last_run_id: String,
    #[serde(default)]
    last_status: Status,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    last_error: String,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    max_runs: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    run_count: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    yolo: bool,
    #[serde(default)]
    notify: NotifyPolicy,
    #[serde(default, skip_serializing_if = "is_false")]
    autopilot: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    goal: bool,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl Job {
    /// Serializes this job as a Rust schema v1 JSON line object.
    pub fn to_v1_json_line(&self) -> Result<String, RoutineError> {
        validate_name(&self.name)?;
        if self.schedule.is_zero() {
            return Err(RoutineError::InvalidJob(format!(
                "routines: job {:?} missing schedule",
                self.name
            )));
        }
        if self.prompt.is_empty() {
            return Err(RoutineError::InvalidJob(format!(
                "routines: job {:?} missing prompt",
                self.name
            )));
        }
        let wire = JobWire {
            schema_version: Some(SCHEMA_VERSION),
            name: self.name.clone(),
            schedule: self.schedule.raw().to_owned(),
            prompt: self.prompt.clone(),
            project_root: self.project_root.clone(),
            created_at: self.created_at,
            next_run_at: self.next_run_at,
            last_run_at: self.last_run_at,
            last_run_id: self.last_run_id.clone(),
            last_status: self.last_status,
            last_error: self.last_error.clone(),
            max_runs: self.max_runs,
            run_count: self.run_count,
            yolo: self.yolo,
            notify: self.notify,
            autopilot: self.autopilot,
            goal: self.goal,
        };
        serde_json::to_string(&wire)
            .map_err(|e| RoutineError::Other(format!("routines: encode job {:?}: {e}", self.name)))
    }

    /// Parses a Rust schema v1 JSON line object into a validated [`Job`].
    pub fn from_v1_json_line(line: &str) -> Result<Self, RoutineError> {
        let wire: JobWire = serde_json::from_str(line)
            .map_err(|e| RoutineError::InvalidJob(format!("routines: parse job json: {e}")))?;
        match wire.schema_version {
            Some(SCHEMA_VERSION) => {}
            Some(other) => {
                return Err(RoutineError::InvalidJob(format!(
                    "routines: unsupported jobs schema_version {other} (expected {SCHEMA_VERSION})"
                )));
            }
            None => {
                return Err(RoutineError::InvalidJob(
                    "routines: missing schema_version in jobs.jsonl record".into(),
                ));
            }
        }
        validate_name(&wire.name)?;
        if wire.prompt.is_empty() {
            return Err(RoutineError::InvalidJob(format!(
                "routines: job {:?} missing prompt",
                wire.name
            )));
        }
        let schedule = Schedule::parse(&wire.schedule).map_err(|e| {
            RoutineError::InvalidSchedule(format!(
                "routines: job {:?} has invalid schedule: {e}",
                wire.name
            ))
        })?;
        Ok(Self {
            name: wire.name,
            schedule,
            prompt: wire.prompt,
            project_root: wire.project_root,
            created_at: wire.created_at,
            next_run_at: wire.next_run_at,
            last_run_at: wire.last_run_at,
            last_run_id: wire.last_run_id,
            last_status: wire.last_status,
            last_error: wire.last_error,
            max_runs: wire.max_runs,
            run_count: wire.run_count,
            yolo: wire.yolo,
            notify: wire.notify,
            autopilot: wire.autopilot,
            goal: wire.goal,
        })
    }
}
