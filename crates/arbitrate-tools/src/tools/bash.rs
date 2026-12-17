//! Permission-gated shell execution backed by the session process manager.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use arbitrate_core::childenv;
use arbitrate_state::checkpoint::{ActionSummary, ChangeKind, CheckpointManager};
use serde::Deserialize;

use crate::bgjob::{
    BgJobError, ForegroundJob, ForegroundOutput, Job, Manager, SpawnError, SpawnSpec, Status,
    WaitReason,
};
use crate::cancel::ExecContext;
use crate::permission::{Action, Display, EffectPermit, Kind};
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, missing_field, unmarshal_strict,
};
use crate::sandbox;

use super::session_tasks::SessionTasks;
use super::snapshotter::{self, CheckpointSlot, CheckpointSource};

#[cfg(unix)]
#[path = "bash/unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "bash/windows.rs"]
mod platform;

const FIELDS: &[&str] = &["command", "timeout_ms", "run_in_background"];
const SCHEMA: &str = r#"{
  "type":"object",
  "properties":{
    "command":{"type":"string","description":"Shell command. Runs under bash -c on Unix or the configured native shell on Windows."},
    "timeout_ms":{"type":"integer","minimum":100,"maximum":600000,"description":"Foreground timeout, default 120000 milliseconds."},
    "run_in_background":{"type":"boolean","description":"Return a background job ID immediately. Use monitor for output, waiting, or termination."}
  },
  "required":["command"],
  "additionalProperties":false
}"#;
const DESCRIPTION: &str = "Execute one shell command, subject to user approval. Use read, grep, list_dir and git for repository inspection. Output includes the head and tail of long results. For long-running work, return a background job ID and track it with monitor.";
const OUTPUT_BYTES: usize = 32 * 1024;
const HEAD_BYTES: usize = 8 * 1024;
const ELISION_MARKER_BYTES: usize = 128;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Shell {
    #[default]
    Native,
    PowerShell,
}

pub type CommandGuard = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[derive(Clone)]
pub struct BashOptions {
    pub path_dirs: Vec<PathBuf>,
    pub env_passthrough: Vec<String>,
    pub env_overrides: Vec<(String, String)>,
    pub sandbox: Option<sandbox::Options>,
    pub shell: Shell,
    pub command_guard: Option<CommandGuard>,
    pub checkpoint: Option<Arc<CheckpointManager>>,
}

impl Default for BashOptions {
    fn default() -> Self {
        Self {
            path_dirs: std::env::var_os("PATH")
                .map_or_else(Vec::new, |path| std::env::split_paths(&path).collect()),
            env_passthrough: Vec::new(),
            env_overrides: Vec::new(),
            sandbox: None,
            shell: Shell::Native,
            command_guard: None,
            checkpoint: None,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Args {
    command: String,
    timeout_ms: i64,
    run_in_background: bool,
}

struct ShellArgv {
    program: PathBuf,
    args: Vec<String>,
    #[cfg(windows)]
    raw_tail: Option<String>,
}

pub struct Bash {
    manager: Arc<Manager>,
    options: BashOptions,
    checkpoint: CheckpointSource,
    tasks: Arc<SessionTasks>,
}

impl Bash {
    pub fn new(manager: Arc<Manager>, options: BashOptions) -> Self {
        let checkpoint = CheckpointSource::Static(options.checkpoint.clone());
        Self {
            manager,
            options,
            checkpoint,
            tasks: Arc::default(),
        }
    }

    pub fn with_checkpoint_slot(mut self, slot: CheckpointSlot) -> Self {
        self.options.checkpoint = None;
        self.checkpoint = CheckpointSource::Dynamic(slot);
        self
    }

    pub(super) fn with_session_tasks(mut self, tasks: Arc<SessionTasks>) -> Self {
        self.tasks = tasks;
        self
    }

    async fn run(
        &self,
        ctx: &ExecContext,
        raw: &str,
        before_spawn: impl FnOnce() + Send + 'static,
    ) -> Result<String, ToolError> {
        let args: Args = unmarshal_strict("bash", raw, FIELDS)?;
        if args.command.trim().is_empty() {
            return Err(missing_field("bash", "command", raw, FIELDS));
        }
        if args.command.contains('\0') {
            return Err(ToolError::InvalidArgs(
                "bash: command cannot contain NUL".into(),
            ));
        }

        check_cancelled(ctx)?;
        if let Some(reason) = self
            .options
            .command_guard
            .as_ref()
            .and_then(|guard| guard(&args.command))
        {
            return Ok(format!("[bash: blocked — {reason}]\n$ {}", args.command));
        }
        let lookup = lookup_name(&args);
        let action = Action {
            kind: Kind::Bash,
            path: None,
            command: Some(args.command.clone()),
            read_only: lookup.is_some(),
            display: Display::default(),
        };
        let permit = ctx.policy().authorize_effect(&action).await?;
        check_cancelled(ctx)?;
        permit.verify()?;
        if let Some(name) = lookup {
            return self.lookup(name);
        }

        let timeout = if args.timeout_ms <= 0 {
            120_000
        } else {
            args.timeout_ms.min(600_000)
        };
        let manager = Arc::clone(&self.manager);
        let options = self.options.clone();
        let checkpoint = self.checkpoint.current();
        let command = args.command.clone();
        let launch = self
            .tasks
            .run(
                "bash",
                ctx,
                move |ctx| {
                    let launch = Launch {
                        options: &options,
                        checkpoint: checkpoint.as_deref(),
                        ctx,
                        permit,
                        command,
                        background: args.run_in_background,
                    };
                    start_process(manager, launch, before_spawn)
                },
                |_| "undelivered process handed to manager for cleanup".into(),
            )
            .await?;
        match &launch.job {
            StartedJob::Background(job) => {
                check_cancelled(ctx)?;
                let result = format!(
                    "[bg: started {}] $ {}\nTrack with the monitor tool: monitor(job={:?}, action=poll|wait|kill).",
                    job.id(),
                    args.command,
                    job.id(),
                );
                launch.release();
                Ok(result)
            }
            StartedJob::Foreground(job) => {
                let result = foreground_result(
                    job,
                    ctx,
                    &args.command,
                    Duration::from_millis(timeout as u64),
                    self.options.sandbox.is_some(),
                )
                .await;
                launch.release();
                result
            }
        }
    }

    fn lookup(&self, name: &str) -> Result<String, ToolError> {
        let result = self
            .options
            .path_dirs
            .iter()
            .filter(|dir| dir.is_absolute())
            .find_map(|directory| platform::executable(directory, name));
        result
            .map(|path| format!("{}\n", path.display()))
            .ok_or_else(|| {
                ToolError::Execution(format!(
                    "bash: executable {name:?} not found in absolute host PATH directories"
                ))
            })
    }
}

impl Tool for Bash {
    fn name(&self) -> &str {
        "bash"
    }
    fn description(&self) -> &str {
        DESCRIPTION
    }
    fn schema_json(&self) -> &str {
        SCHEMA
    }

    fn plan_analyze_check(&self, final_raw_args: &str) -> PlanAnalyzeDecision {
        match serde_json::from_str::<Args>(final_raw_args) {
            Ok(args) if lookup_name(&args).is_none() => PlanAnalyzeDecision::Deny {
                reason: "plan mode: only command -v or which with one executable name is allowed in bash".into(),
                hint: Some("use read, grep, list_dir, or git for inspection".into()),
            },
            _ => PlanAnalyzeDecision::DelegateToToolCheck,
        }
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw_args: &'a str) -> ToolFuture<'a> {
        Box::pin(self.run(ctx, raw_args, || {}))
    }
}

fn lookup_name(args: &Args) -> Option<&str> {
    if args.run_in_background || args.command.contains(['\n', '\r']) {
        return None;
    }
    let mut words = args.command.split_ascii_whitespace();
    let name = match words.next()? {
        "which" => words.next()?,
        "command" if words.next() == Some("-v") => words.next()?,
        _ => return None,
    };
    let mut bytes = name.bytes();
    if words.next().is_some()
        || !bytes
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric() || first == b'_')
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || b"_.+-".contains(&byte))
    {
        return None;
    }
    Some(name)
}

fn check_cancelled(ctx: &ExecContext) -> Result<(), ToolError> {
    if ctx.is_cancelled() {
        return Err(ToolError::Cancelled("bash".into()));
    }
    Ok(())
}

struct Launch<'a> {
    options: &'a BashOptions,
    checkpoint: Option<&'a CheckpointManager>,
    ctx: &'a ExecContext,
    permit: EffectPermit,
    command: String,
    background: bool,
}

impl Launch<'_> {
    fn check(&self) -> Result<(), ToolError> {
        check_cancelled(self.ctx)?;
        self.permit.verify()?;
        Ok(())
    }

    fn spec(&self, mut argv: ShellArgv) -> Result<SpawnSpec, ToolError> {
        if let Some(sandbox_options) = &self.options.sandbox {
            let executable = argv.program.to_str().ok_or_else(|| {
                ToolError::Execution("bash: sandbox executable path must be UTF-8".into())
            })?;
            let (program, args) = sandbox::argv(sandbox_options, executable, &argv.args)
                .map_err(|error| ToolError::Execution(error.to_string()))?;
            argv.program = program.into();
            argv.args = args;
        }
        Ok(SpawnSpec {
            program: argv.program,
            args: argv.args,
            cwd: Some(self.permit.cwd().to_path_buf()),
            env: Some(shell_environment(self.options)?),
        })
    }
}

fn start_process(
    manager: Arc<Manager>,
    launch: Launch<'_>,
    before_spawn: impl FnOnce(),
) -> Result<Started, ToolError> {
    launch.check()?;
    let argv = platform::argv(launch.options.shell, &launch.command)?;
    #[cfg(windows)]
    let raw_tail = argv.raw_tail.clone();
    let spec = launch.spec(argv)?;
    let mut gate_error = None;
    let spawner = || {
        before_spawn();
        let mut authorize = || {
            launch.check().map_err(|error| {
                let message = error.to_string();
                gate_error = Some(error);
                SpawnError {
                    message,
                    uncleaned: None,
                }
            })
        };
        authorize()?;
        snapshotter::git_checkpoint(
            launch.checkpoint,
            launch.ctx,
            &launch.permit,
            &ActionSummary {
                kind: ChangeKind::MutatingBash,
                label: launch.command.clone(),
            },
        );
        #[cfg(unix)]
        let result = platform::spawn(&spec, authorize);
        #[cfg(windows)]
        let result = platform::spawn(&spec, raw_tail.as_deref(), authorize);
        result
    };
    let result = if launch.background {
        manager
            .launch_process_with_hook(&launch.command, &spec, spawner)
            .map(StartedJob::Background)
    } else {
        manager
            .spawn_foreground_with_hook(&launch.command, &spec, spawner)
            .map(StartedJob::Foreground)
    };
    result
        .map(|job| Started {
            manager,
            job,
            armed: true,
            runtime: tokio::runtime::Handle::current(),
        })
        .map_err(|error| {
            gate_error.unwrap_or_else(|| ToolError::Execution(format!("bash: {error}")))
        })
}

fn shell_environment(options: &BashOptions) -> Result<Vec<(String, String)>, ToolError> {
    let keep: Vec<_> = options.env_passthrough.iter().map(String::as_str).collect();
    let inherited = childenv::sanitized(&keep);
    let mut env: Vec<_> = inherited
        .iter()
        .filter_map(|entry| entry.split_once('='))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    for (name, value) in &options.env_overrides {
        if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
            return Err(ToolError::Execution(
                "bash: invalid explicit environment entry".into(),
            ));
        }
        env.retain(|(key, _)| {
            if cfg!(windows) {
                !key.eq_ignore_ascii_case(name)
            } else {
                key != name
            }
        });
        env.push((name.clone(), value.clone()));
    }
    #[cfg(windows)]
    env.sort_unstable_by_key(|(name, _)| name.to_uppercase());
    Ok(env)
}

enum StartedJob {
    Background(Arc<Job>),
    Foreground(ForegroundJob),
}

struct Started {
    manager: Arc<Manager>,
    job: StartedJob,
    armed: bool,
    runtime: tokio::runtime::Handle,
}

impl Started {
    fn release(mut self) {
        self.armed = false;
        if let StartedJob::Foreground(job) = &self.job {
            self.manager.release_foreground(job);
        }
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        match &self.job {
            StartedJob::Background(job) => job.request_managed_kill(),
            StartedJob::Foreground(job) => {
                job.request_kill();
                let manager = Arc::clone(&self.manager);
                let job = job.clone();
                self.runtime.spawn(async move {
                    let _ = job.wait(None, None).await;
                    manager.release_foreground(&job);
                });
            }
        }
    }
}

async fn foreground_result(
    job: &ForegroundJob,
    ctx: &ExecContext,
    command: &str,
    timeout: Duration,
    sandboxed: bool,
) -> Result<String, ToolError> {
    let waited = job.wait(Some(timeout), ctx.cancel().cloned()).await;
    let (timed_out, cancelled) = match waited {
        Ok(waited) => (waited.reason == WaitReason::Timeout, ctx.is_cancelled()),
        Err(BgJobError::Cancelled(_)) => (false, true),
        Err(error) => {
            let cleanup = job
                .kill()
                .await
                .err()
                .map_or_else(String::new, |e| format!("; {e}"));
            return Err(ToolError::Execution(format!("bash: {error}{cleanup}")));
        }
    };
    let cleanup_error = if timed_out || cancelled {
        job.kill().await.err()
    } else {
        None
    };
    let result = job.poll();
    let cleanup_detail = result
        .cleanup_error
        .or_else(|| cleanup_error.map(|error| error.to_string()));
    let (output, elided) = clamp_output(job.head_tail_snapshot());
    let mut header = format!(
        "$ {command}\n(exit={}, elapsed={}ms",
        result.exit_code,
        result.elapsed.as_millis()
    );
    if timed_out {
        header.push_str(", TIMED OUT");
    }
    if elided > 0 {
        use std::fmt::Write;
        let _ = write!(
            header,
            ", {elided} bytes elided mid-output (head+tail kept)"
        );
    }
    header.push_str(")\n");
    header.push_str(&output);
    if let Some(cleanup_detail) = cleanup_detail {
        header.push_str(&format!(
            "\n[bash: process cleanup failed: {cleanup_detail}]"
        ));
    }
    if sandboxed
        && result.exit_code == sandbox::TRAMPOLINE_FAIL_EXIT_CODE
        && cfg!(target_os = "linux")
    {
        header.push_str("\n[sandbox: Landlock launcher or child exited with code 127]");
    }
    if let Some((_, tool)) = [
        ("ls", "list_dir"),
        ("cat", "read"),
        ("head", "read"),
        ("tail", "read"),
        ("grep", "grep"),
        ("find", "grep"),
        ("git", "git"),
    ]
    .into_iter()
    .find(|(program, _)| Some(*program) == command.split_ascii_whitespace().next())
    {
        header.push_str(&format!(
            "\n[hint: use the {tool} tool for repository inspection]"
        ));
    }
    if cancelled {
        Err(ToolError::Cancelled(header))
    } else if result.status == Status::CleanupFailed && !timed_out {
        Err(ToolError::Execution(header))
    } else {
        Ok(header)
    }
}

fn clamp_output(capture: ForegroundOutput) -> (String, u64) {
    let capture_gap = capture.capture_gap_bytes();
    let ForegroundOutput {
        head,
        tail,
        total_bytes,
    } = capture;
    let tail_offset = total_bytes.saturating_sub(tail.len() as u64);
    if total_bytes <= OUTPUT_BYTES as u64 && capture_gap == 0 {
        let mut combined = head;
        combined.extend_from_slice(&tail[combined.len().saturating_sub(tail_offset as usize)..]);
        return (bounded_text(&combined), 0);
    }
    let mut head_end = head.len().min(HEAD_BYTES);
    if let Some(newline) = head[..head_end].iter().rposition(|byte| *byte == b'\n') {
        head_end = newline + 1;
    } else {
        head_end = utf8_boundary(&head, head_end);
    }
    let tail_budget = OUTPUT_BYTES - head_end - ELISION_MARKER_BYTES;
    let overlap = (head_end as u64).saturating_sub(tail_offset) as usize;
    let mut tail_start = tail.len().saturating_sub(tail_budget).max(overlap);
    if tail_start > 0 || tail_offset != 0 {
        if let Some(newline) = tail[tail_start..].iter().position(|byte| *byte == b'\n')
            && tail_start + newline + 1 < tail.len()
        {
            tail_start += newline + 1;
        } else {
            while tail.get(tail_start).is_some_and(|byte| byte & 0xc0 == 0x80) {
                tail_start += 1;
            }
        }
    }
    let omitted = tail_offset + tail_start as u64 - head_end as u64;
    let head = bounded_text(&head[..head_end]);
    let tail = bounded_text(&tail[tail_start..]);
    if omitted == 0 {
        return (head + &tail, 0);
    }
    (
        format!(
            "{head}\n\n... [{omitted} bytes elided from the middle of the output; head and tail kept] ...\n\n{tail}"
        ),
        omitted,
    )
}

fn utf8_boundary(bytes: &[u8], mut at: usize) -> usize {
    while at > 0 && bytes.get(at).is_some_and(|byte| byte & 0xc0 == 0x80) {
        at -= 1;
    }
    at
}

/// Keep the output byte budget intact even when a child emits invalid UTF-8.
fn bounded_text(mut bytes: &[u8]) -> String {
    let mut output = String::new();
    loop {
        match std::str::from_utf8(bytes) {
            Ok(suffix) => {
                output.push_str(suffix);
                return output;
            }
            Err(error) => {
                let end = error.valid_up_to();
                output.push_str(std::str::from_utf8(&bytes[..end]).expect("valid UTF-8 prefix"));
                let invalid = error.error_len().unwrap_or(bytes.len() - end);
                output.extend(std::iter::repeat_n('?', invalid));
                bytes = &bytes[end + invalid..];
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::callbacks::{ApprovalCallback, ApprovalDecision, ApprovalFuture, ApprovalRequest};
    use crate::permission::{Policy, Preference, Workflow};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Approve(AtomicUsize);

    impl ApprovalCallback for Approve {
        fn approve<'a>(&'a self, _: &'a ApprovalRequest) -> ApprovalFuture<'a> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(std::future::ready(Ok(ApprovalDecision::AllowOnce)))
        }
    }

    #[tokio::test]
    async fn policy_changes_at_process_boundary_do_not_start_foreground_or_background() {
        let root = std::env::temp_dir().join(format!("arbitrate-bash-gate-{}", std::process::id()));
        std::fs::create_dir_all(root.join("other")).unwrap();
        for background in [false, true] {
            for reanchor in [false, true] {
                let manager = Arc::new(Manager::new());
                let bash = Bash::new(Arc::clone(&manager), BashOptions::default());
                let policy = Arc::new(Policy::new(&root, Preference::Ask).unwrap());
                let approvals = Arc::new(Approve::default());
                policy.set_approval_callback(Some(approvals.clone()));
                let destructive = Arc::new(AtomicUsize::new(0));
                let count = Arc::clone(&destructive);
                policy.set_on_destructive(Some(Arc::new(move |_| {
                    count.fetch_add(1, Ordering::Relaxed);
                })));
                let ctx = ExecContext::new(Arc::clone(&policy));
                let new_root = root.join("other");
                let raw = serde_json::json!({
                    "command":"printf escaped > escaped",
                    "run_in_background":background,
                })
                .to_string();
                let result = bash
                    .run(&ctx, &raw, move || {
                        if reanchor {
                            policy.reanchor(new_root).unwrap();
                        } else {
                            policy.set_workflow(Workflow::PlanAnalyze);
                        }
                    })
                    .await;
                assert!(result.unwrap_err().is_denied());
                assert_eq!(approvals.0.load(Ordering::Relaxed), 1);
                assert_eq!(destructive.load(Ordering::Relaxed), 0);
                assert!(!root.join("escaped").exists());
                assert!(!root.join("other/escaped").exists());
                assert!(manager.get("fg-1").is_none());
                assert!(manager.get("bg-1").is_none());
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
