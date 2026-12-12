//! Observe and retire background jobs owned by this session.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use crate::bgjob::{BgJobError, Job, Manager, PollResult, Status, WaitReason};
use crate::cancel::ExecContext;
use crate::permission::{PermissionError, Workflow};
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, missing_field, unmarshal_strict,
};

const FIELDS: &[&str] = &["job", "action", "timeout_ms", "until_regex"];
const SCHEMA: &str = r#"{
  "type":"object",
  "properties":{
    "job":{"type":"string","description":"Background job handle from bash, e.g. bg-1."},
    "action":{"type":"string","enum":["poll","wait","kill"],"description":"Poll for new output, wait for exit or a match, or kill the job."},
    "timeout_ms":{"type":"integer","minimum":100,"maximum":600000,"description":"Wait timeout, default 120000 milliseconds."},
    "until_regex":{"type":"string","description":"Return when this regular expression matches job output."}
  },
  "required":["job"],
  "additionalProperties":false
}"#;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Args {
    job: String,
    action: String,
    timeout_ms: i64,
    until_regex: String,
}

pub struct Monitor {
    manager: Arc<Manager>,
}

impl Monitor {
    pub fn new(manager: Arc<Manager>) -> Self {
        Self { manager }
    }

    async fn run(&self, ctx: &ExecContext, raw: &str) -> Result<String, ToolError> {
        let args: Args = unmarshal_strict("monitor", raw, FIELDS)?;
        if args.job.is_empty() {
            return Err(missing_field("monitor", "job", raw, FIELDS));
        }
        check_cancelled(ctx)?;
        let job = self.manager.background_job(&args.job).map_err(map_error)?;
        match args.action.as_str() {
            "" | "poll" => {
                let result = self.manager.poll(&args.job).map_err(map_error)?;
                Ok(render(&args.job, result, None, true))
            }
            "wait" => {
                let timeout = u64::try_from(args.timeout_ms)
                    .ok()
                    .map(Duration::from_millis);
                let result = self
                    .manager
                    .wait(
                        &args.job,
                        Some(&args.until_regex),
                        timeout,
                        ctx.cancel().cloned(),
                    )
                    .await
                    .map_err(map_error)?;
                let extra = match result.reason {
                    WaitReason::Timeout => Some("wait timed out"),
                    WaitReason::Matched => Some("until_regex matched"),
                    WaitReason::Cancelled => {
                        return Err(ToolError::Cancelled("monitor wait".into()));
                    }
                    WaitReason::Exited => None,
                };
                let output = PollResult {
                    window: result.window,
                    dropped: result.dropped,
                    status: result.status,
                    exit_code: result.exit_code,
                    elapsed: result.elapsed,
                    cleanup_error: result.cleanup_error,
                };
                Ok(render(&args.job, output, extra, true))
            }
            "kill" => kill(ctx, &job, || {}).await,
            other => Err(ToolError::InvalidArgs(format!(
                "monitor: unknown action {other:?} (valid: poll, wait, kill)"
            ))),
        }
    }
}

impl Tool for Monitor {
    fn name(&self) -> &str {
        "monitor"
    }
    fn description(&self) -> &str {
        "Track a background shell job. Poll returns new output and status, wait blocks until exit, a regex match or timeout, and kill terminates the job."
    }
    fn schema_json(&self) -> &str {
        SCHEMA
    }

    fn plan_analyze_check(&self, final_raw_args: &str) -> PlanAnalyzeDecision {
        if serde_json::from_str::<Args>(final_raw_args).is_ok_and(|args| args.action == "kill") {
            PlanAnalyzeDecision::Deny {
                reason: "plan mode: monitor kill is not allowed".into(),
                hint: Some("use monitor poll or wait to observe a running job".into()),
            }
        } else {
            PlanAnalyzeDecision::DelegateToToolCheck
        }
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw_args: &'a str) -> ToolFuture<'a> {
        Box::pin(self.run(ctx, raw_args))
    }
}

async fn kill(
    ctx: &ExecContext,
    job: &Job,
    before_kill: impl FnOnce(),
) -> Result<String, ToolError> {
    before_kill();
    check_cancelled(ctx)?;
    if ctx.workflow() == Workflow::PlanAnalyze {
        return Err(PermissionError::denied("plan mode: monitor kill is not allowed").into());
    }
    job.kill_self().await.map_err(map_error)?;
    Ok(render(job.id(), job.status_snapshot(), None, false))
}

fn check_cancelled(ctx: &ExecContext) -> Result<(), ToolError> {
    if ctx.is_cancelled() {
        Err(ToolError::Cancelled("monitor".into()))
    } else {
        Ok(())
    }
}

fn map_error(error: BgJobError) -> ToolError {
    match error {
        BgJobError::Cancelled(_) => ToolError::Cancelled("monitor wait".into()),
        BgJobError::InvalidRegex { .. } => ToolError::InvalidArgs(error.to_string()),
        _ => ToolError::Execution(error.to_string()),
    }
}

fn render(id: &str, snapshot: PollResult, extra: Option<&str>, include_output: bool) -> String {
    use std::fmt::Write;
    let PollResult {
        window,
        dropped,
        status,
        exit_code,
        elapsed,
        cleanup_error,
    } = snapshot;
    let mut result = format!("[{id}: {}", status.as_str());
    if matches!(status, Status::Exited | Status::Killed) {
        let _ = write!(result, " code={exit_code}");
    }
    let _ = write!(result, ", elapsed={}ms", elapsed.as_millis());
    if let Some(extra) = extra {
        let _ = write!(result, ", {extra}");
    }
    result.push(']');
    if let Some(cleanup_error) = cleanup_error {
        let _ = write!(result, "\ncleanup failed: {cleanup_error}");
    }
    if include_output {
        result.push('\n');
        if dropped > 0 {
            let _ = writeln!(
                result,
                "... {dropped} earlier bytes dropped (output buffer overflow) ..."
            );
        }
        if window.is_empty() && dropped == 0 {
            result.push_str("(no new output)");
        }
        result.push_str(&String::from_utf8_lossy(&window));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission::{Policy, Preference};

    #[tokio::test]
    async fn workflow_change_after_lookup_prevents_termination() {
        let manager = Manager::new();
        let registered = manager.launch("fixture").unwrap();
        registered.set_killer(Arc::new(|| panic!("must not request termination")));
        let job = manager.background_job(registered.id()).unwrap();
        let policy = Arc::new(Policy::new(std::env::temp_dir(), Preference::Yolo).unwrap());
        let ctx = ExecContext::new(Arc::clone(&policy));
        let result = kill(&ctx, &job, || policy.set_workflow(Workflow::PlanAnalyze)).await;
        assert!(result.unwrap_err().is_denied());
        assert_eq!(job.status(), Status::Running);
        // Finish the in-memory fixture without calling its panic-on-kill witness.
        job.finish(0);
    }
}
