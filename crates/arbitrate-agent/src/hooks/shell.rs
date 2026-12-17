use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use arbitrate_tools::bgjob::{CaptureStatus as ProcessStatus, CapturedOutput as ProcessOutput};
use arbitrate_tools::bgjob::{SpawnSpec, capture_process};
use arbitrate_tools::cancel::CancelSignal;

use crate::hooksconfig::{AuditEntry, AuditLog, Config, Event, Hook, SyntaxCheck, SyntaxChecker};

use super::{
    HookError, HookFuture, NotificationEvent, Observer, PostToolUseEvent, PreCompactEvent,
    PrePromptHook, PrePromptIn, PrePromptOut, PreToolUseHook, PreToolUseIn, PreToolUseOut,
    PreTurnEvent, Registry, SessionEndEvent, SessionStartEvent, StopEvent, SubagentStartEvent,
    SubagentStopEvent,
};

const RESULT_BYTES: usize = 4096;
const TRUNCATION: &str = " [truncated]";
type Env = Vec<(String, String)>;

#[derive(Clone, Debug)]
pub struct ProcessCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Protocol overrides applied to the inherited process environment.
    pub env: Vec<(String, String)>,
    pub timeout: Duration,
}

pub trait ProcessExecutor: Send + Sync {
    fn run<'a>(
        &'a self,
        request: ProcessCommand,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ProcessOutput>;
}

#[derive(Default)]
pub struct NativeProcessExecutor;

impl ProcessExecutor for NativeProcessExecutor {
    fn run<'a>(
        &'a self,
        request: ProcessCommand,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ProcessOutput> {
        let spec = SpawnSpec {
            program: request.program,
            args: request.args,
            cwd: Some(request.cwd),
            env: None,
        };
        Box::pin(capture_process(
            spec,
            request.env,
            request.timeout,
            cancel.cloned(),
        ))
    }
}

pub struct BashSyntaxChecker {
    executor: Arc<dyn ProcessExecutor>,
}

impl Default for BashSyntaxChecker {
    fn default() -> Self {
        Self::with_executor(Arc::new(NativeProcessExecutor))
    }
}

impl BashSyntaxChecker {
    pub fn with_executor(executor: Arc<dyn ProcessExecutor>) -> Self {
        Self { executor }
    }
}

impl SyntaxChecker for BashSyntaxChecker {
    fn check<'a>(
        &'a self,
        cwd: &'a Path,
        command: &'a str,
        timeout: Duration,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, SyntaxCheck> {
        Box::pin(async move {
            let result = self
                .executor
                .run(
                    ProcessCommand {
                        program: "bash".into(),
                        args: vec!["-n".into(), "-c".into(), command.into()],
                        cwd: cwd.into(),
                        env: vec![("LC_ALL".into(), "C".into())],
                        timeout,
                    },
                    cancel,
                )
                .await;
            if let Some(error) = result.cleanup_error {
                return SyntaxCheck::Unavailable(format!("process cleanup failed: {error}"));
            }
            match result.status {
                ProcessStatus::Exited(0) => SyntaxCheck::Valid,
                ProcessStatus::Exited(code) => {
                    let stderr = String::from_utf8_lossy(&result.stderr);
                    if code == 2
                        && (stderr.contains("syntax error") || stderr.contains("unexpected EOF"))
                    {
                        SyntaxCheck::Invalid(stderr.trim().into())
                    } else {
                        SyntaxCheck::Unavailable(format!(
                            "bash -n exited with code {code}: {}",
                            stderr.trim()
                        ))
                    }
                }
                ProcessStatus::TimedOut => {
                    SyntaxCheck::Unavailable(format!("timed out after {}ms", timeout.as_millis()))
                }
                ProcessStatus::Cancelled => {
                    SyntaxCheck::Unavailable("syntax check cancelled".into())
                }
                ProcessStatus::Failed(error) => SyntaxCheck::Unavailable(error),
            }
        })
    }
}

#[derive(Clone, Debug)]
pub struct ShellContext {
    pub version: String,
    pub session_id: String,
    pub project_id: String,
    pub cwd: PathBuf,
}

/// One immutable shell-hook configuration snapshot for the session.
pub struct ShellRunner {
    config: Config,
    context: ShellContext,
    session_id_source: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    audit: Option<AuditLog>,
    diagnostics: Arc<dyn Fn(&str) + Send + Sync>,
    executor: Arc<dyn ProcessExecutor>,
    clock: Arc<dyn Fn() -> Duration + Send + Sync>,
}

impl ShellRunner {
    pub fn new(
        config: Config,
        context: ShellContext,
        audit: Option<AuditLog>,
        diagnostics: impl Fn(&str) + Send + Sync + 'static,
    ) -> Self {
        let start = Instant::now();
        Self {
            config,
            context,
            session_id_source: None,
            audit,
            diagnostics: Arc::new(diagnostics),
            executor: Arc::new(NativeProcessExecutor),
            clock: Arc::new(move || start.elapsed()),
        }
    }

    pub fn with_session_id_source(mut self, source: Arc<dyn Fn() -> String + Send + Sync>) -> Self {
        self.session_id_source = Some(source);
        self
    }

    fn current_session_id(&self) -> String {
        self.session_id_source
            .as_ref()
            .map_or_else(|| self.context.session_id.clone(), |source| source())
    }

    pub fn with_executor(mut self, executor: Arc<dyn ProcessExecutor>) -> Self {
        self.executor = executor;
        self
    }

    pub fn with_clock(mut self, clock: impl Fn() -> Duration + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Registers the configured shell faces after in-process decorators.
    pub fn register(self: &Arc<Self>, registry: &mut Registry) {
        let active = |event| !self.config.hooks(event).is_empty();
        if active(Event::PreTool) {
            registry.register_pre_tool_use("shell pre_tool", self.clone());
        }
        if active(Event::PostTool) {
            registry.register_post_tool_use("shell post_tool", self.clone());
        }
        if active(Event::PrePrompt) {
            registry.register_pre_turn("shell pre_prompt", self.clone());
        }
        if active(Event::SessionStart) {
            registry.register_session_start("shell session_start", self.clone());
        }
        if active(Event::SessionEnd) {
            registry.register_session_end("shell session_end", self.clone());
        }
        if active(Event::SubagentStart) {
            registry.register_subagent_start("shell subagent_start", self.clone());
        }
        if active(Event::SubagentStop) {
            registry.register_subagent_stop("shell subagent_stop", self.clone());
        }
        if active(Event::Stop) {
            registry.register_stop("shell stop", self.clone());
        }
        if active(Event::PreCompact) {
            registry.register_pre_compact("shell pre_compact", self.clone());
        }
        if active(Event::Notification) {
            registry.register_notification("shell notification", self.clone());
        }
        if active(Event::PrePromptInject) {
            registry.register_pre_prompt(
                "shell pre_prompt_inject",
                Arc::new(InjectShell(self.clone())),
            );
        }
    }

    fn env(&self, event: Event, session_id: &str, extra: Env) -> Env {
        let ctx = &self.context;
        let mut env = environment([
            ("SEEK_VERSION", ctx.version.as_str()),
            ("SEEK_SESSION_ID", session_id),
            ("SEEK_PROJECT_ID", &ctx.project_id),
            ("SEEK_PROJECT_PATH", &ctx.cwd.to_string_lossy()),
            ("SEEK_EVENT", event.as_str()),
        ]);
        env.extend(extra);
        env
    }

    async fn run(
        &self,
        hook: &Hook,
        tool: &str,
        session_id: &str,
        env: &Env,
        cancel: Option<&CancelSignal>,
    ) -> Run {
        let mut entry = AuditEntry {
            session_id: session_id.to_owned(),
            event: hook.event,
            hook: hook.name.clone(),
            tool: tool.into(),
            exit_code: -1,
            denied: false,
            duration_ms: 0,
            reason: String::new(),
            injected_bytes: None,
        };
        if let Some(reason) = &hook.skip_reason {
            entry.reason = format!("skipped: {reason}");
            return Run {
                entry,
                stdout: None,
            };
        }

        let started = (self.clock)();
        let output = self
            .executor
            .run(
                ProcessCommand {
                    program: "bash".into(),
                    args: vec!["-c".into(), hook.command.clone()],
                    cwd: self.context.cwd.clone(),
                    env: env.clone(),
                    timeout: Duration::from_millis(hook.timeout_ms),
                },
                cancel,
            )
            .await;
        let elapsed = (self.clock)().saturating_sub(started);
        entry.duration_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let reason = match output.status {
            ProcessStatus::Exited(0) if output.cleanup_error.is_none() => {
                entry.exit_code = 0;
                return Run {
                    entry,
                    stdout: Some(stdout.into_owned()),
                };
            }
            ProcessStatus::Exited(0) => "could not finish hook process cleanup".into(),
            ProcessStatus::Exited(code) => {
                entry.exit_code = code;
                let stdout = stdout.trim();
                if hook.event == Event::PreTool && !stdout.is_empty() {
                    stdout.into()
                } else {
                    format!("hook {:?} exited with code {code}", hook.name)
                }
            }
            ProcessStatus::TimedOut => {
                format!("hook {:?} timed out after {}ms", hook.name, hook.timeout_ms)
            }
            ProcessStatus::Cancelled => format!("hook {:?} cancelled", hook.name),
            ProcessStatus::Failed(error) => {
                format!("hook {:?} could not execute: {error}", hook.name)
            }
        };
        entry.denied = hook.event == Event::PreTool;
        entry.reason = if let Some(error) = output.cleanup_error {
            format!("{reason}; process cleanup: {error}")
        } else {
            reason
        };
        (self.diagnostics)(&entry.reason);
        Run {
            entry,
            stdout: None,
        }
    }

    async fn append(&self, entry: AuditEntry) {
        if let Some(audit) = self.audit.clone() {
            match tokio::task::spawn_blocking(move || audit.append(entry)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => (self.diagnostics)(&format!("hook audit write failed: {err}")),
                Err(err) => (self.diagnostics)(&format!("hook audit task failed: {err}")),
            }
        }
    }

    async fn observe_shell(
        &self,
        event: Event,
        tool: Option<&str>,
        extra: Env,
        cancel: Option<&CancelSignal>,
    ) {
        let session_id = self.current_session_id();
        let env = self.env(event, &session_id, extra);
        for hook in self.config.hooks(event) {
            if tool.is_none_or(|tool| hook.matches_tool(tool)) {
                let run = self
                    .run(hook, tool.unwrap_or_default(), &session_id, &env, cancel)
                    .await;
                self.append(run.entry).await;
            }
        }
    }
}

struct Run {
    entry: AuditEntry,
    stdout: Option<String>,
}

impl PreToolUseHook for ShellRunner {
    fn on_pre_tool_use<'a>(
        &'a self,
        input: PreToolUseIn<'a>,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PreToolUseOut, HookError>> {
        Box::pin(async move {
            let event = Event::PreTool;
            let session_id = self.current_session_id();
            let env = self.env(event, &session_id, tool_env(input.name, input.args));
            for hook in self
                .config
                .hooks(event)
                .iter()
                .filter(|hook| hook.matches_tool(input.name))
            {
                let run = self.run(hook, input.name, &session_id, &env, cancel).await;
                let deny = run.entry.denied.then(|| run.entry.reason.clone());
                self.append(run.entry).await;
                if let Some(deny) = deny {
                    return Ok(PreToolUseOut { deny, args: None });
                }
            }
            Ok(PreToolUseOut::default())
        })
    }
}

fn environment<const N: usize>(vars: [(&str, &str); N]) -> Env {
    vars.into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect()
}

fn tool_env(name: &str, args: &str) -> Env {
    let compact = serde_json::from_str::<serde_json::Value>(args)
        .ok()
        .map(|value| value.to_string());
    environment([
        ("SEEK_TOOL_NAME", name),
        (
            "SEEK_TOOL_ARGS_JSON",
            compact.as_deref().unwrap_or_else(|| args.trim()),
        ),
    ])
}

impl Observer<PostToolUseEvent> for ShellRunner {
    fn observe<'a>(
        &'a self,
        event: &'a PostToolUseEvent,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ()> {
        let mut env = tool_env(&event.name, &event.args);
        let result = truncate(&event.result, RESULT_BYTES);
        env.extend(environment([
            (
                "SEEK_TOOL_EXIT_OK",
                if event.error.is_none() { "1" } else { "0" },
            ),
            ("SEEK_TOOL_RESULT", &result),
        ]));
        Box::pin(self.observe_shell(Event::PostTool, Some(&event.name), env, cancel))
    }
}

macro_rules! observer {
    ($event:ty, $shell:ident, $env:expr) => {
        impl Observer<$event> for ShellRunner {
            fn observe<'a>(
                &'a self,
                event: &'a $event,
                cancel: Option<&'a CancelSignal>,
            ) -> HookFuture<'a, ()> {
                let env = ($env)(event);
                Box::pin(self.observe_shell(Event::$shell, None, env, cancel))
            }
        }
    };
}

observer!(PreTurnEvent, PrePrompt, |_| Env::new());
observer!(SessionStartEvent, SessionStart, |_| Env::new());
observer!(SessionEndEvent, SessionEnd, |_| Env::new());
observer!(
    SubagentStartEvent,
    SubagentStart,
    |event: &SubagentStartEvent| environment([
        ("SEEK_SUBAGENT_SID", &event.sid),
        ("SEEK_SUBAGENT_TYPE", &event.kind),
        ("SEEK_SUBAGENT_DESC", &event.description),
    ])
);
observer!(
    SubagentStopEvent,
    SubagentStop,
    |event: &SubagentStopEvent| environment([
        ("SEEK_SUBAGENT_SID", &event.sid),
        ("SEEK_SUBAGENT_TYPE", &event.kind),
        ("SEEK_SUBAGENT_DESC", &event.description),
        ("SEEK_SUBAGENT_STATUS", &event.status),
        ("SEEK_SUBAGENT_TURNS", &event.turns.to_string()),
        ("SEEK_SUBAGENT_TOKENS", &event.tokens.to_string()),
    ])
);
observer!(StopEvent, Stop, |event: &StopEvent| environment([
    ("SEEK_STOP_TURNS", &event.turns.to_string()),
    ("SEEK_STOP_FINISH", &event.finish),
]));
observer!(PreCompactEvent, PreCompact, |event: &PreCompactEvent| {
    environment([("SEEK_COMPACT_TRIGGER", &event.trigger)])
});
observer!(
    NotificationEvent,
    Notification,
    |event: &NotificationEvent| environment([
        ("SEEK_NOTIFY_KIND", &event.kind),
        ("SEEK_NOTIFY_TITLE", &event.title),
    ])
);

struct InjectShell(Arc<ShellRunner>);

impl PrePromptHook for InjectShell {
    fn on_pre_prompt<'a>(
        &'a self,
        _: PrePromptIn<'a>,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PrePromptOut, HookError>> {
        Box::pin(async move {
            let shell = &self.0;
            let event = Event::PrePromptInject;
            let session_id = shell.current_session_id();
            let env = shell.env(event, &session_id, Env::new());
            let mut out = PrePromptOut::default();
            for hook in shell.config.hooks(event) {
                let mut run = shell.run(hook, "", &session_id, &env, cancel).await;
                if let Some(stdout) = run.stdout {
                    let content = stdout.trim_end_matches(['\r', '\n']);
                    let (content, truncated) = if content.len() > hook.max_bytes {
                        (truncate(content, hook.max_bytes), true)
                    } else {
                        (content.into(), false)
                    };
                    run.entry.injected_bytes = Some(content.len());
                    if truncated {
                        run.entry.reason = format!("truncated at max_bytes={}", hook.max_bytes);
                    }
                    if !content.is_empty() {
                        let name = xml_attribute(&hook.name);
                        out.prepend.push(format!(
                            "<context type=\"hook\" name=\"{name}\">\n{content}\n</context>"
                        ));
                    }
                }
                shell.append(run.entry).await;
            }
            Ok(out)
        })
    }
}

fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.into();
    }
    let mut cut = limit;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{TRUNCATION}", &text[..cut])
}

fn xml_attribute(name: &str) -> String {
    use std::fmt::Write as _;

    let mut escaped = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            '\t' | '\r' | '\n' => {
                let _ = write!(escaped, "&#{};", u32::from(ch));
            }
            ch if ch.is_control() => escaped.push('\u{fffd}'),
            ch => escaped.push(ch),
        }
    }
    escaped
}
