//! One-shot `schedule_wakeup` LLM tool backed by `routines::Store`.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use arbitrate_state::atomic::format_rfc3339_utc;

use crate::cancel::ExecContext;
use crate::permission::{PermissionError, Workflow};
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, missing_field, unmarshal_strict,
};
use crate::routines::job::{Job, NotifyPolicy, Status};
use crate::routines::run::new_run_id;
use crate::routines::schedule::{Schedule, format_go_duration_secs};
use crate::routines::store::{ClockFn, CreateAttempt, CreateOptions, Store};

pub const TOOL_NAME: &str = "schedule_wakeup";
pub const MIN_DELAY_SECONDS: i64 = 60;
pub const MAX_DELAY_SECONDS: i64 = 86_400;
pub const MAX_PROMPT_BYTES: usize = 32 * 1024;

const VALID_FIELDS: &[&str] = &["delay_seconds", "prompt"];

const DESCRIPTION: &str = "Schedule a one-shot wakeup: register a cron job that fires <delay_seconds> seconds from now (60s-86400s = 1min-24h), runs the supplied <prompt> via a fresh `arbitrate -p` subprocess, then auto-deletes itself. Use for \"check this CI in 5 minutes\" / \"follow up on this PR in an hour\" / \"remind me tomorrow\" patterns where you want to act on something later without blocking the current turn. The wakeup sees NO context from this conversation beyond the prompt — write it self-contained. Result is wire-format `[schedule: waking at <iso8601>]` so subsequent turns can reference it.";

const SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "delay_seconds": {
      "type": "integer",
      "minimum": 60,
      "maximum": 86400,
      "description": "Seconds from now until the wakeup fires. Minimum 60 (1 minute); maximum 86400 (24 hours). Sub-minute wake-ups not supported — schedule.@every floor."
    },
    "prompt": {
      "type": "string",
      "description": "The user prompt fed to the wakeup-run subprocess. The wakeup runs in a FRESH arbitrate with no memory of this conversation — write a self-contained briefing including any context the wakeup needs."
    }
  },
  "required": ["delay_seconds", "prompt"],
  "additionalProperties": false
}"#;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Args {
    delay_seconds: i64,
    prompt: String,
}

fn fail_wire(reason: &str, hint: impl std::fmt::Display) -> String {
    format!("[schedule: failed reason={reason}] {hint}")
}

/// LLM-facing tool that schedules a one-shot wakeup job (`max_runs = 1`).
pub struct WakeupTool {
    store: Arc<Store>,
    clock: ClockFn,
}

impl WakeupTool {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            clock: Arc::new(arbitrate_state::atomic::unix_now_secs),
        }
    }

    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }
}

impl Tool for WakeupTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema_json(&self) -> &str {
        SCHEMA
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn plan_analyze_check(&self, _final_raw_args: &str) -> PlanAnalyzeDecision {
        PlanAnalyzeDecision::Deny {
            reason: "plan mode: schedule_wakeup is not allowed".into(),
            hint: Some("produce a plan in your response instead".into()),
        }
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw_args: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            if ctx.is_cancelled() {
                return Err(ToolError::Cancelled("schedule_wakeup cancelled".into()));
            }
            if ctx.workflow() == Workflow::PlanAnalyze {
                return Err(ToolError::PermissionDenied(PermissionError::denied(
                    "plan mode: schedule_wakeup is not allowed",
                )));
            }

            let args: Args = unmarshal_strict(TOOL_NAME, raw_args, VALID_FIELDS)?;
            if args.prompt.is_empty() {
                return Err(missing_field(TOOL_NAME, "prompt", raw_args, VALID_FIELDS));
            }
            if args.delay_seconds == 0 {
                return Err(missing_field(
                    TOOL_NAME,
                    "delay_seconds",
                    raw_args,
                    VALID_FIELDS,
                ));
            }
            if args.delay_seconds < MIN_DELAY_SECONDS {
                return Ok(fail_wire(
                    "delay_too_short",
                    format!(
                        "delay_seconds={} below minimum {MIN_DELAY_SECONDS} (Schedule.@every floor)",
                        args.delay_seconds
                    ),
                ));
            }
            if args.delay_seconds > MAX_DELAY_SECONDS {
                return Ok(fail_wire(
                    "delay_too_long",
                    format!(
                        "delay_seconds={} above maximum {MAX_DELAY_SECONDS} (24h); split into earlier wakeup that re-schedules",
                        args.delay_seconds
                    ),
                ));
            }
            if args.prompt.len() > MAX_PROMPT_BYTES {
                return Ok(fail_wire(
                    "prompt_too_long",
                    format!("prompt exceeds {MAX_PROMPT_BYTES} bytes; trim or split"),
                ));
            }

            let now = (self.clock)();
            let sched_raw = format!("@every {}", format_go_duration_secs(args.delay_seconds));
            let schedule = match Schedule::parse(&sched_raw) {
                Ok(s) => s,
                Err(err) => return Ok(fail_wire("schedule_build_error", err)),
            };

            let name = format!("wakeup-{}", new_run_id(now));
            let next_run = now.saturating_add(args.delay_seconds);
            let job = Arc::new(Job {
                name: name.clone(),
                schedule,
                prompt: args.prompt,
                project_root: String::new(),
                created_at: now,
                next_run_at: Some(next_run),
                last_run_at: None,
                last_run_id: String::new(),
                last_status: Status::Scheduled,
                last_error: String::new(),
                max_runs: 1,
                run_count: 0,
                yolo: true,
                notify: NotifyPolicy::Always,
                autopilot: false,
                goal: false,
            });

            loop {
                let store = self.store.clone();
                let job = job.clone();
                let context = ctx.clone();
                let attempt = tokio::task::spawn_blocking(move || {
                    store.try_create(&job, CreateOptions::default(), || context.is_cancelled())
                })
                .await;
                match attempt {
                    Ok(Ok(CreateAttempt::Created)) => {
                        return Ok(format!(
                            "[schedule: waking at {}] (job {name})",
                            format_rfc3339_utc(next_run)
                        ));
                    }
                    Ok(Ok(CreateAttempt::Cancelled)) => break,
                    Ok(Ok(CreateAttempt::Busy)) => {
                        tokio::select! {
                            () = ctx.cancelled() => break,
                            () = tokio::time::sleep(Duration::from_millis(25)) => {}
                        }
                    }
                    Ok(Err(err)) => return Ok(fail_wire("store_error", err)),
                    Err(err) => return Ok(fail_wire("store_error", err)),
                }
            }
            Err(ToolError::Cancelled("schedule_wakeup cancelled".into()))
        })
    }
}
