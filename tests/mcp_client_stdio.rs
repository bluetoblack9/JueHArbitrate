#[path = "support/mcp_fixture.rs"]
mod mcp_fixture;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use arbitrate_core::paths::{Paths, project_mcp_json};
use arbitrate_tools::{
    askuser, bgjob,
    cancel::{CancelSource, ExecContext},
    lspclient,
    mcp::{Client, ErrorKind, Limits},
    mcpconfig::{self, Authorization, ServerEntry},
    mcptool::{DiscoveryOptions, load_servers, prompt_section},
    permission::{Policy, Preference},
    registry::{Registry, ToolError},
    tools::{
        BuiltinDependencies, McpOptions, MemoryDependencies, SessionOptions, assemble_session,
        plan, propose, skillinstall,
    },
};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout};

use mcp_fixture::mock_path;

fn install_mock(directory: &Path) {
    let target = directory.join(mock_path().file_name().unwrap());
    // A concurrent fork can inherit a copy's writable descriptor until exec,
    // causing ETXTBSY on Linux. Link the already-built executable instead.
    #[cfg(unix)]
    std::os::unix::fs::symlink(mock_path(), target).unwrap();
    #[cfg(not(unix))]
    fs::copy(mock_path(), target).unwrap();
}

fn initialization_deadline() -> Instant {
    Instant::now() + DiscoveryOptions::default().discovery_timeout
}

fn script(stall_call: bool, reverse: bool) -> Value {
    let mut tools = vec![
        json!({"name":"raw","description":"Fixture tool.","inputSchema":{"type":"object","properties":{"one":{"type":"string"}}}}),
        json!({"name":"other","inputSchema":{"type":"object"}}),
    ];
    if reverse {
        tools.reverse();
    }
    let call = if stall_call {
        json!({"match_method":"tools/call","match_tool":"raw","stall":true})
    } else {
        json!({"match_method":"tools/call","match_tool":"raw","respond":{"jsonrpc":"2.0","result":{
            "content":[{"type":"text","text":"first"},{"type":"image"},{"type":"text","text":"second"}]
        }}})
    };
    json!([
        {"match_method":"initialize","respond":{"jsonrpc":"2.0","result":{
            "protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"stdio fixture","version":"1"}
        }}},
        {"match_method":"tools/list","respond":{"jsonrpc":"2.0","result":{"tools":tools}}},
        call
    ])
}

fn configured_project(root: &support::TempRoot) -> PathBuf {
    let cwd = root.project_canonical("canonical-project");
    let programs = cwd.join("programs");
    fs::create_dir(&programs).unwrap();
    install_mock(&programs);
    let relative = Path::new("programs").join(mock_path().file_name().unwrap());
    let config = project_mcp_json(&cwd);
    fs::create_dir(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        json!({
            "mcpServers":{"fixture":{"command": relative,"args":["fixture with spaces.json"]}}
        })
        .to_string(),
    )
    .unwrap();
    cwd
}

fn configure_recording_stdio_server(cwd: &Path) {
    fs::write(cwd.join("fixture.json"), script(false, false).to_string()).unwrap();
    let config = project_mcp_json(cwd);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        config,
        json!({"mcpServers": {"fixture": {
            "command": mock_path(),
            "args": ["fixture.json", "--record-pid"]
        }}})
        .to_string(),
    )
    .unwrap();
}

fn session_dependencies(cwd: &Path, paths: &Paths) -> BuiltinDependencies {
    BuiltinDependencies {
        worktrees: None,
        ask_user: Arc::new(askuser::Policy::new(askuser::Mode::Disabled)),
        proposal_sink: Arc::new(ProposalSink),
        proposal: Default::default(),
        plan: Arc::new(plan::Plan::new(None)),
        jobs: Arc::new(bgjob::Manager::new()),
        lsp: Arc::new(lspclient::Manager::new(cwd)),
        bash: Default::default(),
        skills: Default::default(),
        skill_stats: None,
        skill_install: skillinstall::SkillInstallOptions {
            cwd: cwd.to_path_buf(),
            user_skills_dir: paths.root().join("skills"),
            tarball_fetcher: None,
            git_fetcher: None,
        },
        memory: MemoryDependencies {
            project: None,
            clock: Arc::new(|| 0),
            enqueue: None,
        },
        deepseek: None,
    }
}

async fn assemble_recording_session(
    root: &support::TempRoot,
    cwd: &Path,
    whitelist: &str,
) -> Result<arbitrate_tools::tools::SessionTools, arbitrate_tools::tools::SessionToolError> {
    let paths = Paths::from_root(root.user_root());
    let config = mcpconfig::assemble(
        mcpconfig::load_user(&paths),
        mcpconfig::load_project(cwd, |candidate, _, _| {
            assert_eq!(candidate, cwd);
            Authorization::Approved
        }),
    );
    let (_source, cancel) = CancelSource::new();
    assemble_session(
        Registry::new(),
        session_dependencies(cwd, &paths),
        SessionOptions {
            whitelist,
            save: false,
            webfetch: None,
            ..SessionOptions::default()
        },
        Some(McpOptions {
            config: &config,
            cwd,
            path_dirs: &[],
            process_limits: Limits::default(),
            discovery: DiscoveryOptions::default(),
        }),
        &cancel,
    )
    .await
}

fn recorded_pids(path: &Path) -> Vec<u32> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|pid| pid.parse().unwrap())
        .collect()
}

#[tokio::test]
async fn scripted_discovery_and_dispatch_use_real_stdio() {
    let root = support::TempRoot::new("mcp-stdio-dispatch");
    let cwd = configured_project(&root);
    let mut outputs = Vec::new();
    for reverse in [false, true] {
        fs::write(
            cwd.join("fixture with spaces.json"),
            script(false, reverse).to_string(),
        )
        .unwrap();
        let assembly = mcpconfig::assemble(
            mcpconfig::load_user(&Paths::from_root(root.user_root())),
            mcpconfig::load_project(&cwd, |candidate, _, _| {
                assert_eq!(candidate, cwd);
                Authorization::Approved
            }),
        );
        let (_, cancel) = CancelSource::new();
        let mut registry = Registry::new();
        let discovery = load_servers(
            &mut registry,
            &assembly,
            &cancel,
            DiscoveryOptions::default(),
            |_, server| {
                std::future::ready(Client::start_server(
                    &server.entry,
                    server.project_cwd().unwrap(),
                    &[],
                    Limits::default(),
                ))
            },
        )
        .await
        .unwrap();
        assert!(
            discovery.diagnostics.is_empty(),
            "{:?}",
            discovery.diagnostics
        );
        assert_eq!(registry.names(), ["fixture__other", "fixture__raw"]);
        let wire = serde_json::to_vec(registry.wire()).unwrap();
        let prompt = prompt_section(&discovery.servers, assembly.prompt_enabled());
        let ctx = ExecContext::new(Arc::new(Policy::new(&cwd, Preference::Deny).unwrap()));
        for _ in 0..2 {
            assert_eq!(
                registry
                    .dispatch(&ctx, "fixture__raw", r#"{"one":"arg"}"#)
                    .await
                    .unwrap(),
                "first\nsecond"
            );
            assert_eq!(serde_json::to_vec(registry.wire()).unwrap(), wire);
            assert_eq!(
                prompt_section(&discovery.servers, assembly.prompt_enabled()),
                prompt
            );
        }
        outputs.push((wire, prompt));
        discovery.session.close().await.unwrap();
    }
    assert_eq!(outputs[0], outputs[1]);
}

struct ProposalSink;

impl propose::Sink for ProposalSink {
    fn approved(&self, _: &[String], _: bool) {}
    fn adjust_requested(&self, _: &str) {}
    fn cancelled(&self) {}
}

#[tokio::test]
async fn session_preserves_discovery_prompt_and_freezes_whitelisted_registry() {
    let root = support::TempRoot::new("mcp-stdio-session");
    let cwd = configured_project(&root);
    let paths = Paths::from_root(root.user_root());
    let config = mcpconfig::assemble(
        mcpconfig::load_user(&paths),
        mcpconfig::load_project(&cwd, |candidate, _, _| {
            assert_eq!(candidate, cwd);
            Authorization::Approved
        }),
    );
    let (_source, cancel) = CancelSource::new();
    let ctx = ExecContext::new(Arc::new(Policy::new(&cwd, Preference::Deny).unwrap()));
    let mut snapshots = Vec::new();
    for reverse in [false, true] {
        let mut script = script(false, reverse);
        script[1]["respond"]["result"]["tools"]
            .as_array_mut()
            .unwrap()
            .insert(1, json!({"name":"hidden","inputSchema":{"type":"object"}}));
        fs::write(cwd.join("fixture with spaces.json"), script.to_string()).unwrap();
        let session = assemble_session(
            Registry::new(),
            session_dependencies(&cwd, &paths),
            SessionOptions {
                whitelist: "read, fixture__raw,fixture__other, fixture__raw",
                save: false,
                webfetch: None,
                ..SessionOptions::default()
            },
            Some(McpOptions {
                config: &config,
                cwd: &cwd,
                path_dirs: &[],
                process_limits: Limits::default(),
                discovery: DiscoveryOptions::default(),
            }),
            &cancel,
        )
        .await
        .unwrap();
        assert!(
            session.startup_diagnostics().is_empty(),
            "{:?}",
            session.startup_diagnostics()
        );
        let registry = session.registry();
        let names = ["fixture__other", "fixture__raw", "read"];
        assert!(registry.is_frozen());
        assert_eq!(registry.names(), names);
        assert!(
            registry
                .wire()
                .iter()
                .map(|spec| spec.name.as_str())
                .eq(names)
        );
        let wire = serde_json::to_vec(registry.wire()).unwrap();
        let prompt = session.mcp_section().to_owned();
        assert!(
            prompt.contains("fixture__hidden(), fixture__other(), fixture__raw(one?)"),
            "{prompt}"
        );
        assert!(matches!(
            registry.dispatch(&ctx, "fixture__hidden", "{}").await,
            Err(ToolError::UnknownTool { .. })
        ));
        assert_eq!(
            registry
                .dispatch(&ctx, "fixture__raw", r#"{"one":"arg"}"#)
                .await
                .unwrap(),
            "first\nsecond"
        );
        assert_eq!(serde_json::to_vec(registry.wire()).unwrap(), wire);
        assert_eq!(session.mcp_section(), prompt);
        assert!(session.shutdown().await.is_empty());
        assert!(matches!(
            registry
                .dispatch(&ctx, "fixture__raw", r#"{"one":"closed"}"#)
                .await,
            Err(ToolError::Execution(_))
        ));
        snapshots.push((wire, prompt));
    }
    assert_eq!(snapshots[0], snapshots[1]);
}

#[tokio::test]
async fn stalled_server_is_killed_and_reaped() {
    let root = support::TempRoot::new("mcp-stdio-stall");
    let cwd = root.project_canonical("project");
    fs::write(cwd.join("fixture.json"), script(true, false).to_string()).unwrap();
    let entry = ServerEntry {
        command: mock_path().to_string_lossy().into_owned(),
        args: vec!["fixture.json".into()],
        ..ServerEntry::default()
    };
    let client = Client::start_server(
        &entry,
        &cwd,
        &[],
        Limits {
            close_grace: Duration::from_millis(100),
            ..Limits::default()
        },
    )
    .unwrap();
    let pid = client.pid().unwrap();
    client
        .initialize(initialization_deadline(), None)
        .await
        .unwrap();
    assert!(process_exists(pid));
    let stalled = client
        .call_tool(
            "raw",
            None,
            Instant::now() + Duration::from_millis(250),
            None,
        )
        .await;
    assert_eq!(stalled.unwrap_err().kind, ErrorKind::Timeout);
    let closing_started = Instant::now();
    let mut abandoned = Box::pin(client.close());
    std::future::poll_fn(|cx| {
        use std::{future::Future, task::Poll};
        assert!(abandoned.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    drop(abandoned);
    let (first, second) = timeout(Duration::from_secs(5), async {
        tokio::join!(client.close(), client.close())
    })
    .await
    .unwrap();
    first.unwrap();
    second.unwrap();
    assert!(closing_started.elapsed() >= Duration::from_millis(100));
    assert!(!process_exists(pid), "server PID {pid} must be reaped");
}

#[tokio::test]
async fn invalid_session_whitelist_closes_and_reaps_discovered_stdio_server() {
    let root = support::TempRoot::new("mcp-stdio-whitelist-reap");
    let cwd = root.project_canonical("project");
    let pid_file = cwd.join("server-pids.txt");
    configure_recording_stdio_server(&cwd);

    let error = match assemble_recording_session(&root, &cwd, "read, missing_tool").await {
        Err(error) => error,
        Ok(session) => {
            let _ = session.shutdown().await;
            panic!("unknown whitelist entry unexpectedly assembled a session");
        }
    };
    assert!(matches!(
        error,
        arbitrate_tools::tools::SessionToolError::UnknownTools { .. }
    ));
    let pids = recorded_pids(&pid_file);
    assert_eq!(pids.len(), 1);
    assert!(!process_exists(pids[0]));
}

#[tokio::test]
async fn concurrent_sessions_own_independent_stdio_connections_and_shutdown() {
    let root = support::TempRoot::new("mcp-stdio-concurrent-sessions");
    let cwd = root.project_canonical("project");
    let pid_file = cwd.join("server-pids.txt");
    configure_recording_stdio_server(&cwd);

    let first = assemble_recording_session(&root, &cwd, "fixture__raw,read")
        .await
        .unwrap();
    let second = assemble_recording_session(&root, &cwd, "fixture__raw,read")
        .await
        .unwrap();
    let pids = recorded_pids(&pid_file);
    assert_eq!(pids.len(), 2);
    let first_pid = pids[0];
    let second_pid = pids[1];
    assert_ne!(first_pid, second_pid);
    assert!(process_exists(first_pid));
    assert!(process_exists(second_pid));

    let ctx = ExecContext::new(Arc::new(Policy::new(&cwd, Preference::Deny).unwrap()));
    for session in [&first, &second] {
        assert_eq!(
            session
                .registry()
                .dispatch(&ctx, "fixture__raw", r#"{"one":"arg"}"#)
                .await
                .unwrap(),
            "first\nsecond"
        );
    }

    assert!(second.shutdown().await.is_empty());
    assert!(!process_exists(second_pid));
    assert!(
        process_exists(first_pid),
        "shutting down one session closed the other"
    );
    assert!(matches!(
        second
            .registry()
            .dispatch(&ctx, "fixture__raw", r#"{"one":"closed"}"#)
            .await,
        Err(ToolError::Execution(_))
    ));
    assert_eq!(
        first
            .registry()
            .dispatch(&ctx, "fixture__raw", r#"{"one":"still-open"}"#)
            .await
            .unwrap(),
        "first\nsecond"
    );

    assert!(first.shutdown().await.is_empty());
    assert!(!process_exists(first_pid));
}

#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    // Signal zero checks process existence without sending a signal and avoids
    // starting a second process merely to inspect the fixture server.
    unsafe extern "C" {
        fn kill(pid: std::ffi::c_int, signal: std::ffi::c_int) -> std::ffi::c_int;
    }
    let result = unsafe { kill(pid as std::ffi::c_int, 0) };
    result == 0 || std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied
}

#[cfg(windows)]
fn process_exists(pid: u32) -> bool {
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).lines().any(|line| {
        line.split(',')
            .nth(1)
            .is_some_and(|field| field.trim_matches('"') == pid.to_string())
    })
}

#[tokio::test]
async fn bare_program_search_uses_only_absolute_host_path_directories() {
    let root = support::TempRoot::new("mcp-stdio-path");
    let cwd = root.project_canonical("project");
    let bin = root.project_canonical("bin");
    let mock = mock_path().file_name().unwrap();
    install_mock(&cwd);
    install_mock(&bin);
    fs::write(cwd.join("fixture.json"), script(false, false).to_string()).unwrap();
    let relative_search = [PathBuf::new(), PathBuf::from(".")];
    let entry = ServerEntry {
        command: mock.to_string_lossy().into_owned(),
        args: vec!["fixture.json".into()],
        ..ServerEntry::default()
    };
    assert!(Client::start_server(&entry, &cwd, &relative_search, Limits::default()).is_err());
    let client = Client::start_server(&entry, &cwd, &[bin], Limits::default()).unwrap();
    client
        .initialize(initialization_deadline(), None)
        .await
        .unwrap();
    client.close().await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn ambiguous_windows_commands_and_batch_wrappers_do_not_start() {
    let root = support::TempRoot::new("mcp-stdio-windows");
    let cwd = root.project_canonical("project");
    let marker = cwd.join("ran");
    fs::write(cwd.join("wrapper.cmd"), "@echo ran > ran\r\n").unwrap();
    for command in [
        r"C:relative.exe",
        r"\root-relative.exe",
        r".\wrapper.cmd",
        "wrapper.CMD",
    ] {
        let entry = ServerEntry {
            command: command.into(),
            ..ServerEntry::default()
        };
        assert!(
            Client::start_server(&entry, &cwd, std::slice::from_ref(&cwd), Limits::default())
                .is_err()
        );
    }
    assert!(!marker.exists());
}

#[cfg(unix)]
#[test]
fn server_environment_is_sanitized_and_explicit_overrides_win() {
    // The test harness subprocess provides synthetic host environment values
    // without mutating this test binary's shared environment.
    const FIXTURE: &str = "ARBITRATE_MCP_ENV_FIXTURE";
    if let Some(dir) = std::env::var_os(FIXTURE) {
        let dir = PathBuf::from(dir);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let entry = ServerEntry {
                command: "/bin/sh".into(),
                args: vec![
                    "-c".into(),
                    r#"printf '%s\n' "${TEST_HOST_TOKEN-unset}" "${SEEK_TEST_SETTING-unset}" "$TEST_PUBLIC" "$TEST_PASS" "$TEST_EXPLICIT_TOKEN" > environment.txt
exec "$@""#.into(),
                    "fixture".into(),
                    mock_path().to_string_lossy().into_owned(),
                    "fixture.json".into(),
                ],
                env: [
                    ("TEST_PUBLIC".into(), "override=x=y".into()),
                    ("TEST_EXPLICIT_TOKEN".into(), "explicit".into()),
                ].into_iter().collect(),
                ..ServerEntry::default()
            };
            let client = Client::start_server(&entry, &dir, &[], Limits::default()).unwrap();
            client.initialize(initialization_deadline(), None).await.unwrap();
            client.close().await.unwrap();
        });
        return;
    }
    let root = support::TempRoot::new("mcp-stdio-env");
    let cwd = root.project_canonical("project");
    fs::write(cwd.join("fixture.json"), script(false, false).to_string()).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "server_environment_is_sanitized_and_explicit_overrides_win",
        ])
        .env(FIXTURE, &cwd)
        .env("TEST_HOST_TOKEN", "host")
        .env("SEEK_TEST_SETTING", "host")
        .env("TEST_PUBLIC", "host")
        .env("TEST_PASS", "from=host")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(cwd.join("environment.txt")).unwrap(),
        "unset\nunset\noverride=x=y\nfrom=host\nexplicit\n"
    );
}
