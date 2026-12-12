use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[cfg(unix)]
use arbitrate_tools::{bgjob::SpawnSpec, permission::Workflow};
use arbitrate_tools::{
    bgjob::{Manager, Status},
    cancel::{CancelSource, ExecContext},
    permission::{Policy, Preference},
    registry::{Registry, ToolError},
    sandbox,
    tools::{
        bash::{Bash, BashOptions},
        monitor::Monitor,
    },
};
use serde_json::json;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-shell-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(arbitrate_core::paths::canonical_project_root(&path).unwrap())
    }

    fn policy(&self, pref: Preference) -> Arc<Policy> {
        Arc::new(Policy::new(&self.0, pref).unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn registry(manager: &Arc<Manager>, options: BashOptions) -> Registry {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Bash::new(Arc::clone(manager), options)))
        .unwrap()
        .register(Arc::new(Monitor::new(Arc::clone(manager))))
        .unwrap();
    registry
}

#[cfg(unix)]
#[tokio::test]
async fn analyze_uses_only_direct_lookup_and_deny_or_cancel_launches_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let bin = fixture.0.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let fake = bin.join("fixture-exe");
    std::fs::write(&fake, "#!/bin/bash\nprintf ran > touched\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    let manager = Arc::new(Manager::new());
    let registry = registry(
        &manager,
        BashOptions {
            path_dirs: vec![PathBuf::new(), PathBuf::from("."), bin],
            ..BashOptions::default()
        },
    );
    let policy = fixture.policy(Preference::Deny);
    let (source, cancel) = CancelSource::new();
    let ctx = ExecContext::with_cancel(Arc::clone(&policy), cancel);
    let launch = r#"{"command":"printf ran > touched","run_in_background":true}"#;
    assert!(
        registry
            .dispatch(&ctx, "bash", launch)
            .await
            .unwrap_err()
            .is_denied()
    );
    assert_eq!(
        registry
            .dispatch(&ctx, "bash", r#"{"command":"which fixture-exe"}"#)
            .await
            .unwrap()
            .trim(),
        fake.to_str().unwrap()
    );
    policy.set_workflow(Workflow::PlanAnalyze);
    assert_eq!(
        registry
            .dispatch(&ctx, "bash", r#"{"command":"command -v fixture-exe"}"#)
            .await
            .unwrap()
            .trim(),
        fake.to_str().unwrap()
    );
    for command in [
        "which fixture-exe --bad",
        "which fixture-exe\nprintf ran > touched",
        "npm ls",
        "go build -n",
        "command -v ./fixture-exe",
        "which --bad",
    ] {
        assert!(
            registry
                .dispatch(&ctx, "bash", &json!({"command":command}).to_string())
                .await
                .unwrap_err()
                .is_denied()
        );
    }
    assert!(
        registry
            .dispatch(
                &ctx,
                "bash",
                r#"{"command":"which fixture-exe","run_in_background":true}"#
            )
            .await
            .unwrap_err()
            .is_denied()
    );
    policy.set_workflow(Workflow::None);
    policy.set_pref(Preference::Yolo);
    source.cancel();
    assert!(
        registry
            .dispatch(&ctx, "bash", launch)
            .await
            .unwrap_err()
            .is_cancelled()
    );
    assert!(!fixture.0.join("touched").exists());
    assert!(manager.get("bg-1").is_none());
    assert!(manager.get("fg-1").is_none());
}

#[tokio::test]
async fn invalid_sandbox_prevents_spawn() {
    let fixture = Fixture::new();
    let manager = Arc::new(Manager::new());
    let registry = registry(
        &manager,
        BashOptions {
            sandbox: Some(sandbox::Options {
                writable_dirs: vec![String::new()],
                allow_network: true,
            }),
            ..BashOptions::default()
        },
    );
    let ctx = ExecContext::new(fixture.policy(Preference::Yolo));
    let error = registry
        .dispatch(&ctx, "bash", r#"{"command":"echo probe"}"#)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("sandbox"));
    assert!(manager.get("fg-1").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn subprocess_uses_policy_cwd_and_filters_inherited_environment() {
    const BENIGN: &str = "ARBITRATE_SHELL_FIXTURE_VALUE";
    const TOKEN: &str = "ARBITRATE_SHELL_FIXTURE_TOKEN";
    const NEIGHBOR: &str = "ARBITRATE_SHELL_FIXTURE_TOKEN_NEIGHBOR";
    if std::env::var_os(BENIGN).is_none() {
        // Set fixture variables on a separate test process to avoid changing
        // the parent test runner's environment.
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "subprocess_uses_policy_cwd_and_filters_inherited_environment",
            ])
            .env(BENIGN, "ordinary")
            .env(TOKEN, "explicit")
            .env(NEIGHBOR, "withheld")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr),
        );
        return;
    }
    let fixture = Fixture::new();
    let manager = Arc::new(Manager::new());
    let ctx = ExecContext::new(fixture.policy(Preference::Yolo));
    for keep in [false, true] {
        let registry = registry(
            &manager,
            BashOptions {
                env_passthrough: if keep { vec![TOKEN.into()] } else { vec![] },
                ..BashOptions::default()
            },
        );
        let command = format!(
            "pwd -P; printf '%s\\n' \"${BENIGN}\" \"${{{TOKEN}-missing}}\" \"${{{NEIGHBOR}-missing}}\"; if read -r line; then exit 7; fi"
        );
        let output = registry
            .dispatch(&ctx, "bash", &json!({"command":command}).to_string())
            .await
            .unwrap();
        let (header, capture) = output.split_once(")\n").unwrap();
        assert!(header.contains("exit=0"), "{header}");
        let allowed = if keep { "explicit" } else { "missing" };
        assert_eq!(
            capture,
            format!("{}\nordinary\n{allowed}\nmissing\n", fixture.0.display())
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn foreground_keeps_true_head_and_tail_and_releases_clean_jobs() {
    let fixture = Fixture::new();
    let manager = Arc::new(Manager::new());
    let registry = registry(&manager, BashOptions::default());
    let ctx = ExecContext::new(fixture.policy(Preference::Yolo));
    let normal = registry
        .dispatch(
            &ctx,
            "bash",
            r#"{"command":"printf stdout; printf stderr >&2; exit 7"}"#,
        )
        .await
        .unwrap();
    assert!(normal.contains("exit=7"), "{normal}");
    assert!(
        normal.contains("stdout") && normal.contains("stderr"),
        "{normal}"
    );
    assert!(manager.get("fg-1").is_none());
    for (index, total) in [32 * 1024, 32 * 1024 + 1, 67 * 1024, 80 * 1024]
        .into_iter()
        .enumerate()
    {
        let fill = total - "START\nVERDICT\n".len();
        let command = format!("printf 'START\n'; printf '%0{fill}d' 0; printf 'VERDICT\n'");
        let result = registry
            .dispatch(&ctx, "bash", &json!({"command":command}).to_string())
            .await
            .unwrap();
        let (header, capture) = result.split_once(")\n").unwrap();
        assert!(capture.starts_with("START\n"));
        assert!(capture.ends_with("VERDICT\n"));
        assert!(capture.len() <= 32 * 1024);
        assert_eq!(capture.matches("VERDICT").count(), 1);
        if total == 32 * 1024 {
            assert_eq!(capture.len(), total);
            assert!(!header.contains("elided"));
        } else {
            let (head, rest) = capture.split_once("\n\n... [").unwrap();
            let (notice, tail) = rest.split_once("] ...\n\n").unwrap();
            let omitted: usize = notice.split_once(' ').unwrap().0.parse().unwrap();
            assert_eq!(omitted, total - head.len() - tail.len());
            assert!(header.contains(&format!("{omitted} bytes elided")));
        }
        assert!(manager.get(&format!("fg-{}", index + 2)).is_none());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn background_lives_after_turn_cancel_and_monitor_tracks_it() {
    let fixture = Fixture::new();
    let manager = Arc::new(Manager::with_config(24, 4));
    let registry = registry(&manager, BashOptions::default());
    let policy = fixture.policy(Preference::Yolo);
    let (source, signal) = CancelSource::new();
    let ctx = ExecContext::with_cancel(Arc::clone(&policy), signal);
    let live = ExecContext::new(Arc::clone(&policy));
    let result = registry
        .dispatch(
            &ctx,
            "bash",
            r#"{"command":"printf '%040dREADY' 0; exec /bin/sleep 30","run_in_background":true}"#,
        )
        .await
        .unwrap();
    assert!(result.contains("bg-1"), "{result}");
    source.cancel();
    assert!(
        registry
            .dispatch(&ctx, "monitor", r#"{"job":"bg-1","action":"wait"}"#)
            .await
            .unwrap_err()
            .is_cancelled()
    );
    let ready = registry
        .dispatch(
            &live,
            "monitor",
            r#"{"job":"bg-1","action":"wait","until_regex":"READY","timeout_ms":3000}"#,
        )
        .await
        .unwrap();
    assert!(
        ready.contains("until_regex matched")
            && ready.contains("dropped")
            && ready.ends_with("READY"),
        "{ready}"
    );
    let empty = registry
        .dispatch(&live, "monitor", r#"{"job":"bg-1"}"#)
        .await
        .unwrap();
    assert!(empty.contains("(no new output)"));
    policy.set_workflow(Workflow::PlanAnalyze);
    assert!(
        registry
            .dispatch(&live, "monitor", r#"{"job":"bg-1","action":"kill"}"#)
            .await
            .unwrap_err()
            .is_denied()
    );
    assert_eq!(manager.get("bg-1").unwrap().status(), Status::Running);
    policy.set_workflow(Workflow::None);
    let killed = registry
        .dispatch(&live, "monitor", r#"{"job":"bg-1","action":"kill"}"#)
        .await
        .unwrap();
    assert!(killed.contains("killed"));
    assert!(
        registry
            .dispatch(&live, "monitor", r#"{"job":"bg-1","action":"kill"}"#)
            .await
            .unwrap()
            .contains("killed")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn monitor_rejects_foreground_jobs_without_consuming_output_or_killing() {
    let fixture = Fixture::new();
    let manager = Arc::new(Manager::new());
    let registry = registry(&manager, BashOptions::default());
    let ctx = ExecContext::new(fixture.policy(Preference::Yolo));
    let job = manager
        .spawn_foreground(
            "fixture",
            &SpawnSpec {
                program: "/bin/bash".into(),
                args: vec!["-c".into(), "printf pending; exec /bin/sleep 30".into()],
                cwd: Some(fixture.0.clone()),
                env: None,
            },
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while job.head_tail_snapshot().total_bytes < b"pending".len() as u64 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for action in ["poll", "wait", "kill"] {
        let error = registry
            .dispatch(
                &ctx,
                "monitor",
                &json!({"job":job.id(),"action":action,"timeout_ms":10}).to_string(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("unknown job"));
    }
    assert_eq!(job.status(), Status::Running);
    job.kill().await.unwrap();
    // The one and only foreground cursor starts at its original position.
    let output = job.poll();
    assert_eq!(output.window, b"pending");
}

#[tokio::test]
async fn monitor_reports_bad_regex_and_cleanup_failure() {
    let fixture = Fixture::new();
    let manager = Arc::new(Manager::new());
    let registry = registry(&manager, BashOptions::default());
    let ctx = ExecContext::new(fixture.policy(Preference::Yolo));
    let job = manager.launch("fixture").unwrap();
    job.set_killer(Arc::new(|| Err("synthetic cleanup failure".into())));
    assert!(matches!(
        registry
            .dispatch(
                &ctx,
                "monitor",
                r#"{"job":"bg-1","action":"wait","until_regex":"["}"#
            )
            .await,
        Err(ToolError::InvalidArgs(_))
    ));
    let cleanup = registry
        .dispatch(&ctx, "monitor", r#"{"job":"bg-1","action":"kill"}"#)
        .await
        .unwrap_err();
    assert!(cleanup.to_string().contains("synthetic cleanup failure"));
    assert!(
        registry
            .dispatch(&ctx, "monitor", r#"{"job":"bg-1"}"#)
            .await
            .unwrap()
            .contains("cleanup_failed")
    );
}

#[tokio::test]
async fn monitor_wait_cancellation_leaves_job_running_and_kill_reports_natural_exit() {
    let fixture = Fixture::new();
    let manager = Arc::new(Manager::new());
    let registry = registry(&manager, BashOptions::default());
    let policy = fixture.policy(Preference::Yolo);
    let (source, signal) = CancelSource::new();
    let ctx = ExecContext::with_cancel(Arc::clone(&policy), signal);
    let job = manager.launch("fixture").unwrap();
    job.set_killer(Arc::new(|| panic!("unexpected termination request")));
    let mut wait = Box::pin(registry.dispatch(
        &ctx,
        "monitor",
        r#"{"job":"bg-1","action":"wait","timeout_ms":3000}"#,
    ));
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    assert!(
        poll_fn(|cx| Poll::Ready(wait.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    source.cancel();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .unwrap()
            .unwrap_err()
            .is_cancelled()
    );
    assert_eq!(job.status(), Status::Running);
    job.finish(5);
    let live = ExecContext::new(policy);
    for _ in 0..2 {
        let exited = registry
            .dispatch(&live, "monitor", r#"{"job":"bg-1","action":"kill"}"#)
            .await
            .unwrap();
        assert!(exited.contains("exited code=5"), "{exited}");
    }
    for action in ["poll", "wait", "kill"] {
        let err = registry
            .dispatch(
                &live,
                "monitor",
                &json!({"job":"bg-99","action":action}).to_string(),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unknown job"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn timeout_and_dropped_foreground_call_reap_without_terminating_background_job() {
    let fixture = Fixture::new();
    let manager = Arc::new(Manager::new());
    let registry = registry(&manager, BashOptions::default());
    let ctx = ExecContext::new(fixture.policy(Preference::Yolo));
    let timed_out = registry
        .dispatch(
            &ctx,
            "bash",
            r#"{"command":"printf timeout-output; exec /bin/sleep 30","timeout_ms":100}"#,
        )
        .await
        .unwrap();
    assert!(timed_out.contains("TIMED OUT"), "{timed_out}");
    assert!(manager.get("fg-1").is_none());
    registry
        .dispatch(
            &ctx,
            "bash",
            r#"{"command":"exec /bin/sleep 30","run_in_background":true}"#,
        )
        .await
        .unwrap();
    let mut waiting = Box::pin(registry.dispatch(
        &ctx,
        "bash",
        r#"{"command":"printf started > foreground; exec /bin/sleep 30"}"#,
    ));
    tokio::select! {
        result = &mut waiting => panic!("foreground completed unexpectedly: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(3), async {
            while !fixture.0.join("foreground").exists() { tokio::task::yield_now().await; }
        }) => result.unwrap(),
    }
    drop(waiting);
    tokio::time::timeout(Duration::from_secs(4), async {
        while manager.get("fg-2").is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(manager.get("bg-1").unwrap().status(), Status::Running);
    let (source, signal) = CancelSource::new();
    let cancel_ctx = ExecContext::with_cancel(fixture.policy(Preference::Yolo), signal);
    let mut waiting = Box::pin(registry.dispatch(
        &cancel_ctx,
        "bash",
        r#"{"command":"printf started > cancelled; exec /bin/sleep 30"}"#,
    ));
    tokio::select! {
        result = &mut waiting => panic!("foreground completed unexpectedly: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(3), async {
            while !fixture.0.join("cancelled").exists() { tokio::task::yield_now().await; }
        }) => result.unwrap(),
    }
    source.cancel();
    assert!(
        tokio::time::timeout(Duration::from_secs(4), waiting)
            .await
            .unwrap()
            .unwrap_err()
            .is_cancelled()
    );
    assert!(manager.get("fg-3").is_none());
    assert!(manager.shutdown().await.is_empty());
}

#[cfg(windows)]
#[tokio::test]
async fn native_windows_shells_keep_quoted_utf16_paths_intact() {
    let fixture = Fixture::new();
    let directory = fixture.0.join("目录 空格");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("消息.txt"), "fixture contents").unwrap();
    let ctx = ExecContext::new(fixture.policy(Preference::Yolo));
    for (shell, command) in [
        (
            arbitrate_tools::tools::bash::Shell::Native,
            r#"type "目录 空格\消息.txt""#,
        ),
        (
            arbitrate_tools::tools::bash::Shell::PowerShell,
            r#"Get-Content -LiteralPath "目录 空格\消息.txt""#,
        ),
    ] {
        let manager = Arc::new(Manager::new());
        let registry = registry(
            &manager,
            BashOptions {
                shell,
                ..BashOptions::default()
            },
        );
        let output = registry
            .dispatch(&ctx, "bash", &json!({"command":command}).to_string())
            .await
            .unwrap();
        assert!(
            output.contains("exit=0") && output.contains("\nfixture contents"),
            "{output}"
        );
    }
}
