use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use arbitrate_agent::hooks::{
    HookError, HookFuture, NotificationEvent, Observer, PrePromptHook, PrePromptIn, PrePromptOut,
    PreToolUseHook, PreToolUseIn, PreToolUseOut, Registry, Slot, StopEvent,
};
use arbitrate_core::types::Message;
use arbitrate_tools::cancel::CancelSignal;

struct Prompt<F>(F);

impl<F> PrePromptHook for Prompt<F>
where
    F: Fn(PrePromptIn<'_>) -> Result<PrePromptOut, HookError> + Send + Sync,
{
    fn on_pre_prompt<'a>(
        &'a self,
        input: PrePromptIn<'a>,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PrePromptOut, HookError>> {
        Box::pin(async move { (self.0)(input) })
    }
}

#[tokio::test]
async fn pre_prompt_commits_only_frontier_outputs() {
    let prior = Message {
        role: "system".into(),
        content: "fixed".into(),
        ..Message::default()
    };
    let mut history = vec![prior.clone()];
    let commits = Arc::new(Mutex::new(Vec::new()));
    let fail_next = Arc::new(AtomicBool::new(true));
    let mut registry = Registry::default();
    registry.register_pre_prompt(
        "rewrite",
        Arc::new(Prompt({
            let commits = Arc::clone(&commits);
            move |input: PrePromptIn<'_>| {
                assert_eq!(input.user_text, "question");
                assert_eq!(input.history[0].content, "fixed");
                let commits = Arc::clone(&commits);
                Ok(PrePromptOut {
                    user_text: "expanded".into(),
                    prepend: vec!["first".into()],
                    on_commit: Some(Box::new(move || commits.lock().unwrap().push(1))),
                })
            }
        })),
    );
    registry.register_pre_prompt(
        "validate",
        Arc::new(Prompt({
            let fail_next = Arc::clone(&fail_next);
            let commits = Arc::clone(&commits);
            move |input: PrePromptIn<'_>| {
                assert_eq!(input.user_text, "expanded");
                assert_eq!(input.history.len(), 1);
                if fail_next.swap(false, Ordering::SeqCst) {
                    return Err("bad decorator".into());
                }
                let commits = Arc::clone(&commits);
                Ok(PrePromptOut {
                    prepend: vec!["second".into()],
                    on_commit: Some(Box::new(move || commits.lock().unwrap().push(2))),
                    ..PrePromptOut::default()
                })
            }
        })),
    );

    let input = PrePromptIn {
        user_text: "question",
        history: &history,
    };
    let error = registry.apply_pre_prompt(input, None).await.err().unwrap();
    assert!(error.to_string().contains("bad decorator"));
    assert_eq!(history, std::slice::from_ref(&prior));
    assert!(commits.lock().unwrap().is_empty());

    let (text, prepend, commit) = registry
        .apply_pre_prompt(input, None)
        .await
        .unwrap()
        .into_parts();
    assert_eq!(text, "expanded");
    assert_eq!(
        prepend
            .iter()
            .map(|m| (m.role.as_str(), m.content.as_str()))
            .collect::<Vec<_>>(),
        [("user", "first"), ("user", "second")]
    );
    assert!(commits.lock().unwrap().is_empty());
    history.extend(prepend);
    history.push(Message {
        role: "user".into(),
        content: text,
        ..Message::default()
    });
    commit.commit();
    assert_eq!(history[0], prior);
    assert_eq!(*commits.lock().unwrap(), [1, 2]);
}

struct Tool<F>(F);

impl<F> PreToolUseHook for Tool<F>
where
    F: Fn(PreToolUseIn<'_>) -> Result<PreToolUseOut, HookError> + Send + Sync,
{
    fn on_pre_tool_use<'a>(
        &'a self,
        input: PreToolUseIn<'a>,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PreToolUseOut, HookError>> {
        Box::pin(async move { (self.0)(input) })
    }
}

#[tokio::test]
async fn pre_tool_chains_redaction_and_short_circuits() {
    let mut registry = Registry::default();
    registry.register_pre_tool_use(
        "redact",
        Arc::new(Tool(|input: PreToolUseIn<'_>| {
            assert_eq!(input.call_id, "call-1");
            assert_eq!(input.args, r#"{"key":"secret"}"#);
            Ok(PreToolUseOut {
                args: Some(r#"{"key":"redacted"}"#.into()),
                ..PreToolUseOut::default()
            })
        })),
    );
    let input = PreToolUseIn {
        call_id: "call-1",
        name: "edit",
        args: r#"{"key":"secret"}"#,
    };
    let redacted = registry.apply_pre_tool_use(input, None).await.unwrap();
    assert_eq!(redacted.args.as_deref(), Some(r#"{"key":"redacted"}"#));
    registry.register_pre_tool_use(
        "policy",
        Arc::new(Tool(|input: PreToolUseIn<'_>| {
            assert_eq!(input.args, r#"{"key":"redacted"}"#);
            Ok(PreToolUseOut {
                deny: "protected file".into(),
                args: Some("ignored".into()),
            })
        })),
    );
    registry.register_pre_tool_use(
        "unreachable",
        Arc::new(Tool(|_: PreToolUseIn<'_>| {
            panic!("denial must short circuit")
        })),
    );

    let out = registry.apply_pre_tool_use(input, None).await.unwrap();
    assert_eq!(out.deny, "protected file");
    assert_eq!(out.args, None);
}

struct Observe<F>(F);

impl<E: Sync, F: Fn(&E) + Send + Sync> Observer<E> for Observe<F> {
    fn observe<'a>(&'a self, event: &'a E, _: Option<&'a CancelSignal>) -> HookFuture<'a, ()> {
        Box::pin(async move { (self.0)(event) })
    }
}

#[tokio::test]
async fn observer_dispatch_is_read_only_and_isolates_failures() {
    let notifications = Arc::new(Mutex::new(Vec::new()));
    let mut registry = Registry::default();
    registry.register_notification(
        "fails",
        Arc::new(Observe(|_: &NotificationEvent| panic!("observer fault"))),
    );
    registry.register_notification(
        "records",
        Arc::new(Observe({
            let notifications = Arc::clone(&notifications);
            move |event: &NotificationEvent| notifications.lock().unwrap().push(event.clone())
        })),
    );
    let event = NotificationEvent {
        kind: "ask_user".into(),
        title: "continue?".into(),
    };
    let failures = registry.notify_notification(&event, None).await;
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].slot, Slot::Notification);
    assert_eq!(failures[0].name, "fails");
    assert_eq!(failures[0].message, "observer fault");
    assert_eq!(*notifications.lock().unwrap(), [event]);
}

#[tokio::test]
async fn scoped_registry_snapshot_excludes_hook() {
    let mut original = Registry::default();
    let excluded = original.register_stop("parent", Arc::new(Observe(|_: &StopEvent| {})));
    original.register_stop("first", Arc::new(Observe(|_: &StopEvent| {})));
    let mut scoped = original.clone_without(excluded);
    scoped.register_stop("child", Arc::new(Observe(|_: &StopEvent| {})));
    original.register_stop("parent-later", Arc::new(Observe(|_: &StopEvent| {})));

    assert_eq!(
        original.names(Slot::Stop),
        ["parent", "first", "parent-later"]
    );
    assert_eq!(scoped.names(Slot::Stop), ["first", "child"]);
}

use std::path::PathBuf;
use std::time::Duration;

use arbitrate_agent::hooks::{
    NativeProcessExecutor, PostToolUseEvent, PreCompactEvent, PreTurnEvent, ProcessCommand,
    ProcessExecutor, ProcessOutput, ProcessStatus, SessionEndEvent, SessionStartEvent,
    ShellContext, ShellRunner, SubagentStartEvent, SubagentStopEvent,
};
use arbitrate_agent::hooksconfig::{AuditLog, Config, Event, Source};
use arbitrate_core::paths::Paths;
use arbitrate_tools::cancel::CancelSource;

#[path = "support/hooks_directory.rs"]
mod hooks_directory;
use hooks_directory::Directory;

struct FakeProcess {
    requests: Mutex<Vec<ProcessCommand>>,
}

impl FakeProcess {
    fn new() -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
        }
    }
}

impl ProcessExecutor for FakeProcess {
    fn run<'a>(
        &'a self,
        request: ProcessCommand,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ProcessOutput> {
        Box::pin(async move {
            let command = request.args.last().unwrap().clone();
            self.requests.lock().unwrap().push(request);
            let (status, stdout) = match command.as_str() {
                "reject" => (ProcessStatus::Exited(9), "  protected\n"),
                "nonzero" => (ProcessStatus::Exited(7), ""),
                "timeout" => (ProcessStatus::TimedOut, "partial output"),
                "missing" => (ProcessStatus::Failed("failed to start bash".into()), ""),
                "cancel" => {
                    cancel.unwrap().cancelled().await;
                    (ProcessStatus::Cancelled, "")
                }
                "unicode" => (ProcessStatus::Exited(0), "éé\n\n"),
                "exact" => (ProcessStatus::Exited(0), "éé\n"),
                "empty" => (ProcessStatus::Exited(0), "\n"),
                "after injection" => (ProcessStatus::Exited(0), "ready\n"),
                _ => (ProcessStatus::Exited(0), "observer output"),
            };
            ProcessOutput {
                status,
                stdout: stdout.as_bytes().into(),
                stderr: Vec::new(),
                cleanup_error: None,
            }
        })
    }
}

fn make_shell(
    config: Config,
    data: &Directory,
    executor: Arc<dyn ProcessExecutor>,
    diagnostics: Arc<Mutex<Vec<String>>>,
) -> (Arc<ShellRunner>, AuditLog) {
    let paths = Paths::from_root(data.path());
    let audit = AuditLog::with_clock(&paths, || 17);
    let shell = ShellRunner::new(
        config,
        ShellContext {
            version: "1.0".into(),
            session_id: "sid".into(),
            project_id: "project".into(),
            cwd: data.path().into(),
        },
        Some(audit.clone()),
        move |diagnostic| diagnostics.lock().unwrap().push(diagnostic.into()),
    )
    .with_executor(executor);
    (Arc::new(shell), audit)
}

#[tokio::test]
async fn shell_pre_tool_denies_and_audits_every_failure() {
    let data = Directory::new();
    for (command, denied, status) in [
        ("reject", "protected", 9),
        ("nonzero", "hook \"policy\" exited with code 7", 7),
        ("timeout", "timed out after 19ms", -1),
        ("missing", "failed to start bash", -1),
    ] {
        let config = Config::decode(
            format!(
                r#"
[[pre_tool]]
name = "policy"
command = "{command}"
timeout_ms = 19
[[pre_tool]]
name = "unreachable"
command = "pass"
"#
            )
            .as_bytes(),
            Source::User,
        )
        .unwrap()
        .0;
        let executor = Arc::new(FakeProcess::new());
        let (shell, audit) = make_shell(config, &data, executor.clone(), Arc::default());
        let mut registry = Registry::default();
        shell.register(&mut registry);
        let out = registry
            .apply_pre_tool_use(
                PreToolUseIn {
                    call_id: "a",
                    name: "edit",
                    args: "",
                },
                None,
            )
            .await
            .unwrap();
        assert!(out.deny.contains(denied), "{}", out.deny);
        assert_eq!(executor.requests.lock().unwrap().len(), 1);
        let rows = audit.read().unwrap();
        let row = rows.last().unwrap();
        assert!(row.entry.denied);
        assert_eq!(row.entry.exit_code, status);
        assert!(row.entry.reason.contains(denied));
        assert_eq!(row.entry.session_id, "sid");
    }
}

#[tokio::test]
async fn shell_order_matching_skip_and_cancel() {
    use arbitrate_agent::hooksconfig::{ProjectGate, SyntaxCheck, SyntaxChecker};

    struct Checker;
    impl SyntaxChecker for Checker {
        fn check<'a>(
            &'a self,
            _: &'a std::path::Path,
            command: &'a str,
            _: Duration,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, SyntaxCheck> {
            Box::pin(async move {
                if command == "skip script" {
                    SyntaxCheck::Invalid("syntax fault".into())
                } else {
                    SyntaxCheck::Valid
                }
            })
        }
    }
    let data = Directory::new();
    let paths = Paths::from_root(data.path());
    std::fs::write(
        paths.user_hooks_toml(),
        r#"
[[pre_tool]]
name = "wrong"
command = "no"
match = { tool = "bash" }
[[pre_tool]]
name = "exact"
command = "pass"
match = { tool = " edit " }
[[pre_tool]]
name = "skipped"
command = "skip script"
match = { tool = " * " }
[[pre_tool]]
name = "cancelled"
command = "cancel"
match = { tool = "   " }
[[pre_tool]]
name = "later"
command = "never runs"
"#,
    )
    .unwrap();
    let check = ProjectGate::new(&paths, data.path(), false)
        .load_hooks(None, &Checker, None)
        .await;
    let executor = Arc::new(FakeProcess::new());
    let (shell, audit) = make_shell(check.config, &data, executor.clone(), Arc::default());
    let mut registry = Registry::default();
    shell.register(&mut registry);
    let (source, signal) = CancelSource::new();
    let outcome = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(
            registry.apply_pre_tool_use(
                PreToolUseIn {
                    call_id: "call",
                    name: "edit",
                    args: r#"{ "n": 2 }"#,
                },
                Some(&signal)
            ),
            async {
                loop {
                    if executor.requests.lock().unwrap().len() == 2 {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                source.cancel();
            }
        )
        .0
    })
    .await
    .unwrap()
    .unwrap();
    assert!(outcome.deny.contains("cancel"));
    let requests = executor.requests.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|r| r.args.last().unwrap().as_str())
            .collect::<Vec<_>>(),
        ["pass", "cancel"]
    );
    assert!(
        requests[0]
            .env
            .iter()
            .any(|(k, v)| k == "SEEK_TOOL_ARGS_JSON" && v == r#"{"n":2}"#)
    );
    let rows = audit.read().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r.entry.hook.as_str())
            .collect::<Vec<_>>(),
        ["exact", "skipped", "cancelled"]
    );
    assert!(!rows[1].entry.denied);
    assert!(rows[1].entry.reason.contains("syntax fault"));
    assert!(rows[2].entry.denied);
}

#[tokio::test]
async fn shell_observers_keep_running_and_use_protocol_env() {
    use std::collections::BTreeMap;

    let data = Directory::new();
    let config = Config::decode(
        br#"
[[post_tool]]
name = 'failure'
command = 'timeout'
[[post_tool]]
name = 'success'
command = 'pass'
[[pre_prompt]]
name = 'once per turn'
command = 'pass'
[[session_start]]
name = 'start'
command = 'pass'
[[session_end]]
name = 'end'
command = 'pass'
[[subagent_start]]
name = 'sub-start'
command = 'pass'
[[subagent_stop]]
name = 'sub-stop'
command = 'pass'
[[stop]]
name = 'stop'
command = 'nonzero'
[[stop]]
name = 'next'
command = 'pass'
[[pre_compact]]
name = 'compact'
command = 'pass'
[[notification]]
name = 'notify'
command = 'pass'
"#,
        Source::User,
    )
    .unwrap()
    .0;
    let executor = Arc::new(FakeProcess::new());
    let diagnostics = Arc::new(Mutex::new(Vec::new()));
    let (shell, audit) = make_shell(config, &data, executor.clone(), Arc::clone(&diagnostics));
    let mut registry = Registry::default();
    shell.register(&mut registry);
    registry
        .notify_post_tool_use(
            &PostToolUseEvent {
                name: "edit".into(),
                result: "x".repeat(4095) + "é",
                error: Some("failed tool".into()),
                ..PostToolUseEvent::default()
            },
            None,
        )
        .await;
    registry
        .notify_pre_turn(&PreTurnEvent::default(), None)
        .await;
    registry
        .notify_session_start(&SessionStartEvent::default(), None)
        .await;
    registry
        .notify_session_end(&SessionEndEvent::default(), None)
        .await;
    registry
        .notify_subagent_start(
            &SubagentStartEvent {
                sid: "sub-1".into(),
                kind: "worker".into(),
                description: "task".into(),
            },
            None,
        )
        .await;
    registry
        .notify_subagent_stop(
            &SubagentStopEvent {
                sid: "sub-1".into(),
                kind: "worker".into(),
                description: "task".into(),
                status: "failed".into(),
                turns: 2,
                tokens: 19,
            },
            None,
        )
        .await;
    registry
        .notify_stop(
            &StopEvent {
                turns: 3,
                finish: "max_turns".into(),
            },
            None,
        )
        .await;
    registry
        .notify_pre_compact(
            &PreCompactEvent {
                trigger: "manual".into(),
            },
            None,
        )
        .await;
    registry
        .notify_notification(
            &NotificationEvent {
                kind: "ask_user".into(),
                title: "pick".into(),
            },
            None,
        )
        .await;
    let environments: Vec<BTreeMap<_, _>> = executor
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| {
            assert_eq!(r.cwd, data.path());
            r.env.iter().cloned().collect()
        })
        .collect();
    let indices = [
        "post_tool",
        "post_tool",
        "pre_prompt",
        "session_start",
        "session_end",
        "subagent_start",
        "subagent_stop",
        "stop",
        "stop",
        "pre_compact",
        "notification",
    ];
    assert_eq!(
        environments
            .iter()
            .map(|env| env["SEEK_EVENT"].as_str())
            .collect::<Vec<_>>(),
        indices
    );
    for env in &environments {
        assert_eq!(env["SEEK_PROJECT_ID"], "project");
        assert_eq!(env["SEEK_SESSION_ID"], "sid");
        assert_eq!(env["SEEK_VERSION"], "1.0");
        assert_eq!(env["SEEK_PROJECT_PATH"], data.path().to_string_lossy());
    }
    let post = &environments[0];
    assert_eq!(post["SEEK_TOOL_ARGS_JSON"], "");
    assert_eq!(post["SEEK_TOOL_NAME"], "edit");
    assert_eq!(post["SEEK_TOOL_EXIT_OK"], "0");
    assert_eq!(post["SEEK_TOOL_RESULT"], "x".repeat(4095) + " [truncated]");
    assert_eq!(environments[5]["SEEK_SUBAGENT_SID"], "sub-1");
    assert_eq!(environments[5]["SEEK_SUBAGENT_TYPE"], "worker");
    assert_eq!(environments[5]["SEEK_SUBAGENT_DESC"], "task");
    assert_eq!(environments[6]["SEEK_SUBAGENT_STATUS"], "failed");
    assert_eq!(environments[6]["SEEK_SUBAGENT_TURNS"], "2");
    assert_eq!(environments[6]["SEEK_SUBAGENT_TOKENS"], "19");
    assert_eq!(environments[8]["SEEK_STOP_TURNS"], "3");
    assert_eq!(environments[8]["SEEK_STOP_FINISH"], "max_turns");
    assert_eq!(environments[9]["SEEK_COMPACT_TRIGGER"], "manual");
    assert_eq!(environments[10]["SEEK_NOTIFY_KIND"], "ask_user");
    assert_eq!(environments[10]["SEEK_NOTIFY_TITLE"], "pick");
    let rows = audit.read().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r.entry.event.as_str())
            .collect::<Vec<_>>(),
        indices
    );
    assert!(rows.iter().all(|r| !r.entry.denied));
    assert_eq!(rows[0].entry.exit_code, -1);
    assert_eq!(rows[7].entry.exit_code, 7);
    assert_eq!(diagnostics.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn shell_inject_is_fifo_and_bounded() {
    let data = Directory::new();
    let project = Config::decode(
        br#"
[[pre_prompt_inject]]
name = 'escaped"&<'
command = 'unicode'
max_bytes = 3
[[pre_prompt_inject]]
name = 'exact'
command = 'exact'
max_bytes = 4
[[pre_prompt_inject]]
name = 'failure'
command = 'nonzero'
[[pre_prompt_inject]]
name = 'empty'
command = 'empty'
"#,
        Source::Project,
    )
    .unwrap()
    .0;
    let user = Config::decode(
        br#"
[[pre_prompt_inject]]
name = 'tail'
command = 'after injection'
"#,
        Source::User,
    )
    .unwrap()
    .0;
    let executor = Arc::new(FakeProcess::new());
    let (shell, audit) = make_shell(
        Config::merge(project, user),
        &data,
        executor,
        Arc::default(),
    );
    let mut registry = Registry::default();
    registry.register_pre_prompt(
        "memory",
        Arc::new(Prompt(|_: PrePromptIn<'_>| {
            Ok(PrePromptOut {
                prepend: vec!["memory".into()],
                ..PrePromptOut::default()
            })
        })),
    );
    shell.register(&mut registry);
    let (text, prepend, _) = registry
        .apply_pre_prompt(
            PrePromptIn {
                user_text: "raw",
                history: &[],
            },
            None,
        )
        .await
        .unwrap()
        .into_parts();
    assert_eq!(text, "raw");
    assert_eq!(
        prepend
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        [
            "memory",
            "<context type=\"hook\" name=\"escaped&quot;&amp;&lt;\">\né [truncated]\n</context>",
            "<context type=\"hook\" name=\"exact\">\néé\n</context>",
            "<context type=\"hook\" name=\"tail\">\nready\n</context>",
        ]
    );
    let rows = audit.read().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r.entry.injected_bytes)
            .collect::<Vec<_>>(),
        [Some(14), Some(4), None, Some(0), Some(5),]
    );
    assert!(rows[0].entry.reason.contains("truncated"));
    assert!(
        rows.iter()
            .all(|r| r.entry.event == Event::PrePromptInject && !r.entry.denied)
    );
}

const PROCESS_MODE: &str = "ARBITRATE_TEST_HOOK_PROCESS";

#[test]
fn hook_child_fixture() {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    use std::thread::sleep;

    let Ok(mode) = std::env::var(PROCESS_MODE) else {
        return;
    };
    match mode.as_str() {
        "io" => {
            let mut bytes = Vec::new();
            std::io::stdin().read_to_end(&mut bytes).unwrap();
            assert!(bytes.is_empty());
            assert_eq!(std::env::var("SEEK_EVENT").unwrap(), "fixture");
            assert!(std::env::var_os("PATH").is_some());
            std::io::stdout().write_all(&vec![b'o'; 96 * 1024]).unwrap();
            std::io::stderr().write_all(&vec![b'e'; 96 * 1024]).unwrap();
        }
        "leader" | "exit-leader" => {
            let barrier = std::env::var_os("ARBITRATE_TEST_HOOK_BARRIER").unwrap();
            // The exit-leader fixture deliberately leaves a descendant holding the pipes.
            #[allow(clippy::zombie_processes)]
            let mut grandchild = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "hook_child_fixture", "--nocapture"])
                .env(PROCESS_MODE, "grandchild")
                .stdin(Stdio::null())
                .spawn()
                .unwrap();
            if mode == "exit-leader" {
                while !std::path::Path::new(&barrier).exists() {
                    sleep(Duration::from_millis(5));
                }
                return;
            }
            let _ = grandchild.wait().unwrap();
        }
        "grandchild" => {
            let barrier = PathBuf::from(std::env::var_os("ARBITRATE_TEST_HOOK_BARRIER").unwrap());
            std::fs::write(&barrier, "ready").unwrap();
            sleep(Duration::from_secs(4));
            std::fs::write(barrier.with_extension("escaped"), "grandchild survived").unwrap();
        }
        mode => panic!("unexpected fixture mode {mode}"),
    }
}

fn fixture_command(data: &Directory, mode: &str, timeout: Duration) -> ProcessCommand {
    ProcessCommand {
        program: std::env::current_exe().unwrap(),
        args: vec![
            "--exact".into(),
            "hook_child_fixture".into(),
            "--nocapture".into(),
        ],
        cwd: data.path().into(),
        env: vec![
            (PROCESS_MODE.into(), mode.into()),
            ("SEEK_EVENT".into(), "fixture".into()),
            (
                "ARBITRATE_TEST_HOOK_BARRIER".into(),
                data.path().join("started").display().to_string(),
            ),
        ],
        timeout,
    }
}

#[tokio::test]
async fn native_shell_process_closes_stdin_and_caps_both_streams() {
    let data = Directory::new();
    let output = NativeProcessExecutor
        .run(fixture_command(&data, "io", Duration::from_secs(3)), None)
        .await;
    assert_eq!(output.status, ProcessStatus::Exited(0), "{output:?}");
    assert_eq!(output.stdout.len(), 64 * 1024);
    assert!(output.stdout.ends_with(&[b'o'; 32]));
    assert_eq!(output.stderr.len(), 64 * 1024);
    assert!(output.stderr.iter().all(|&b| b == b'e'));
}

#[tokio::test]
async fn native_shell_process_reaps_children_on_timeout_and_cancel() {
    for mode in ["timeout", "cancel", "leader exited"] {
        let data = Directory::new();
        let (source, signal) = CancelSource::new();
        let barrier = data.path().join("started");
        let budget = if mode == "timeout" {
            Duration::from_millis(900)
        } else {
            Duration::from_secs(8)
        };
        let fixture = if mode == "leader exited" {
            "exit-leader"
        } else {
            "leader"
        };
        let status = tokio::time::timeout(Duration::from_secs(3), async {
            let (output, ()) = tokio::join!(
                NativeProcessExecutor.run(fixture_command(&data, fixture, budget), Some(&signal)),
                async {
                    if mode == "cancel" {
                        while !barrier.exists() {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        source.cancel();
                    }
                }
            );
            output
        })
        .await
        .unwrap();
        let expected = match mode {
            "timeout" => ProcessStatus::TimedOut,
            "cancel" => ProcessStatus::Cancelled,
            _ => ProcessStatus::Exited(0),
        };
        assert_eq!(status.status, expected, "{mode}: {status:?}");
        assert!(status.cleanup_error.is_none(), "{status:?}");
        assert!(barrier.exists(), "{mode}");
        assert!(!barrier.with_extension("escaped").exists());
    }
}
