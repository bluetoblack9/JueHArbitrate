mod support;
#[path = "support/tools.rs"]
mod tools;

use arbitrate_agent::{
    AgentConfig, Lane,
    autopilot::{Fleet, Status, Task, fleet::ManagerFleet, guard::command_guard},
    session::{SessionBuilder, SessionRuntime, Storage},
};
use arbitrate_core::paths::Paths;
use arbitrate_state::{
    session::{Session, Store},
    subagents::ListFilter,
};
use arbitrate_tools::{cancel::CancelSource, permission::Preference, worktree::is_git_worktree};
use std::{fs, path::Path, process::Command, sync::Arc, time::Duration};
use support::{Script, answer, call, done};
use tokio::sync::{mpsc, watch};
use tools::Dir;

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn init_git(cwd: &Path) {
    git(cwd, &["init", "-q"]);
    fs::write(cwd.join("tracked"), "base\n").unwrap();
    git(cwd, &["add", "tracked"]);
    git(cwd, &["commit", "-qm", "base"]);
}

async fn runtime(paths: &Paths, cwd: &Path, config: AgentConfig) -> SessionRuntime {
    let mut builder = SessionBuilder::new(paths, cwd, config, Preference::Yolo, "date").unwrap();
    builder.autopilot = true;
    builder
        .start(
            Storage::Create {
                store: Store::at(paths.sessions()).unwrap(),
                session: Session::new("model", "", "", false, false).unwrap(),
            },
            &CancelSource::new().1,
        )
        .await
        .unwrap()
}

fn task(label: &str) -> Task {
    Task {
        id: label.into(),
        title: label.into(),
        prompt: format!("perform {label}"),
    }
}

#[test]
fn guard_command_table_uses_go_ascii_precedence() {
    let guard = command_guard();
    for (command, message) in [
        (
            "echo x; git\tpush --force",
            "autopilot runs unattended and does not push — leave local commits for review",
        ),
        (
            "git remote set-url upstream example",
            "autopilot may not change git remotes",
        ),
        (
            "gh release delete fixture",
            "autopilot does not open/merge PRs or change repos — leave local commits for review",
        ),
        ("gh api /read", "autopilot may not call the GitHub API"),
        (
            "gh api /read; git push",
            "autopilot runs unattended and does not push — leave local commits for review",
        ),
        (
            "égit push",
            "autopilot runs unattended and does not push — leave local commits for review",
        ),
    ] {
        assert_eq!(guard(command).as_deref(), Some(message), "{command:?}");
    }
    for command in [
        "git diff",
        "git add -A",
        "git remote show upstream",
        "gh pr view",
        "git PUSH",
        "xgit push",
        "git\u{a0}push",
        "git\u{b}push",
    ] {
        assert_eq!(guard(command), None, "{command:?}");
    }
}

#[tokio::test]
async fn unattended_tool_boundaries_hold_with_the_default_parent_registry() {
    let dir = Dir::new();
    let cwd = dir.0.join("repo");
    fs::create_dir(&cwd).unwrap();
    init_git(&cwd);
    let outside = dir.0.join("outside-created");
    let marker = dir.0.join("spawned");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&dir.0, cwd.join("escape")).unwrap();
        git(&cwd, &["add", "escape"]);
        git(&cwd, &["commit", "-qm", "link"]);
    }
    let make_write = |id, path: &Path, content| {
        call(
            id,
            "write",
            &serde_json::json!({"path":path,"content":content}).to_string(),
        )
    };
    let mut work = vec![
        make_write("outside", &outside, "blocked"),
        make_write("parent", Path::new("../parent-created"), "blocked"),
        make_write("inside", Path::new("new"), "first\n"),
        call("invoke", "bash", &serde_json::json!({
            "command": format!("touch '{}'; git push", marker.display()), "run_in_background": true
        }).to_string()),
    ];
    #[cfg(unix)]
    work.push(make_write(
        "link",
        Path::new("escape/link-created"),
        "blocked",
    ));
    work.push(done("tool_calls"));
    let script = Script::new(vec![
        work,
        answer("first done"),
        vec![
            make_write("loc", Path::new("new"), "second\n"),
            done("tool_calls"),
        ],
        answer("second done"),
    ]);
    let paths = Paths::from_root(dir.0.join("state"));
    let rt = runtime(&paths, &cwd, script.config()).await;
    let fleet = ManagerFleet::new(rt.subagents.as_ref().unwrap().clone(), "glm-5.3".into());
    let (_, cancel) = CancelSource::new();
    let first = fleet.run(task("first"), &cancel).await;
    let second = fleet.run(task("second"), &cancel).await;
    assert_eq!(first.status, Status::Done, "{}", first.summary);
    assert_eq!(second.status, Status::Done, "{}", second.summary);
    let first_tree = first.worktree.unwrap();
    let second_tree = second.worktree.unwrap();
    assert_ne!(first_tree, second_tree);
    assert_eq!(
        fs::read_to_string(first_tree.join("new")).unwrap(),
        "first\n"
    );
    assert_eq!(
        fs::read_to_string(second_tree.join("new")).unwrap(),
        "second\n"
    );
    assert_eq!(fs::read_to_string(cwd.join("tracked")).unwrap(), "base\n");
    assert!(!cwd.join("new").exists());
    assert!(!outside.exists());
    assert!(!marker.exists());
    assert!(!dir.0.join("link-created").exists());
    assert!(!first_tree.parent().unwrap().join("parent-created").exists());
    assert_eq!(
        first.commit,
        git(&first_tree, &["rev-parse", "--short", "HEAD"]).trim()
    );
    assert_eq!(
        (first.files, first.insertions, first.deletions, first.tokens),
        (1, 1, 0, 14)
    );
    // Provider translation caps each of the two 7-token hits at the 5 input tokens.
    let expected = (10.0 * 2.0 + 4.0 * 28.0) / 7.0 / 1_000_000.0;
    assert!(
        (first.cost_usd - expected).abs() < 1e-12,
        "{}",
        first.cost_usd
    );
    assert_eq!(rt.tracker.cumulative().total_tokens, 28);
    assert!(rt.worktrees.as_ref().unwrap().list().is_empty());
    let requests = script.requests.lock().unwrap();
    for exposed in &requests[0].tools {
        assert!(!matches!(
            exposed.name.as_str(),
            "enter_worktree"
                | "exit_worktree"
                | "skill_fetch"
                | "skill_commit"
                | "memory_remember"
                | "memory_amend"
                | "memory_archive"
                | "memory_observe"
        ));
    }
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|msg| msg.role == "tool" && msg.content.contains("does not push"))
    );
}

#[cfg(target_os = "macos")]
fn bash_script(command: &str) -> Arc<Script> {
    Script::new(vec![
        vec![
            call(
                "shell",
                "bash",
                &serde_json::json!({"command": command, "timeout_ms": 30_000}).to_string(),
            ),
            done("tool_calls"),
        ],
        answer("shell done"),
    ])
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn unattended_shell_confines_worktree_writes_and_denies_loopback() {
    use std::{io::ErrorKind, net::TcpListener, os::unix::fs::symlink};

    // Seatbelt allows host temporary directories, so both write probes need a
    // fixture outside those directories to exercise the worktree allowlist.
    let build_dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .canonicalize()
        .unwrap();
    assert!(!build_dir.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    assert!(!build_dir.starts_with("/private/tmp"));
    let root = build_dir.join(format!("autopilot-shell-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let dir = Dir(root);
    let cwd = dir.0.join("repo");
    fs::create_dir(&cwd).unwrap();
    init_git(&cwd);
    symlink(&dir.0, cwd.join("escape")).unwrap();
    git(&cwd, &["add", "escape"]);
    git(&cwd, &["commit", "-qm", "link"]);
    let outside = dir.0.join("outside");
    fs::write(&outside, "fixture\n").unwrap();

    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let connect = format!(
        "/usr/bin/nc -n -z -w 2 127.0.0.1 {}",
        listener.local_addr().unwrap().port()
    );
    let control = Command::new("/bin/bash")
        .args(["-c", &connect])
        .output()
        .unwrap();
    assert!(
        control.status.success(),
        "loopback control failed: {control:?}"
    );
    drop(listener.accept().unwrap());

    let outside_path = outside.to_str().unwrap().replace('\'', "'\\''");
    let script = bash_script(&format!(
        "set -e\n\
         printf 'child\\n' > inside\n\
         if printf 'unexpected\\n' > '{outside_path}'; then exit 10; fi\n\
         if printf 'unexpected\\n' > escape/link-created; then exit 11; fi\n\
         if {connect}; then exit 12; fi"
    ));
    let paths = Paths::from_root(dir.0.join("state"));
    let rt = runtime(&paths, &cwd, script.config()).await;
    let fleet = ManagerFleet::new(rt.subagents.as_ref().unwrap().clone(), String::new());
    let (_, cancel) = CancelSource::new();
    let outcome = fleet.run(task("sandboxed shell"), &cancel).await;
    assert_eq!(outcome.status, Status::Done, "{}", outcome.summary);
    {
        let requests = script.requests.lock().unwrap();
        let result = requests[1]
            .messages
            .iter()
            .find(|msg| msg.role == "tool")
            .expect("shell result");
        assert!(result.content.contains("\n(exit=0,"), "{}", result.content);
    }
    let path = outcome.worktree.unwrap();
    assert_eq!(git(&path, &["show", "HEAD:inside"]), "child\n");
    assert!(!cwd.join("inside").exists());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "fixture\n");
    assert!(!dir.0.join("link-created").exists());
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn clean_checkout_stays_registered_and_non_git_cannot_start_a_child() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("state"));
    let cwd = dir.0.join("repo");
    fs::create_dir(&cwd).unwrap();
    let (_, cancel) = CancelSource::new();
    assert!(!is_git_worktree(&cwd, &cancel).await);
    let script = Script::new(vec![answer("no changes")]);
    let rt = runtime(&paths, &cwd, script.config()).await;
    let fleet = ManagerFleet::new(rt.subagents.as_ref().unwrap().clone(), String::new());
    let failed = fleet.run(task("no checkout"), &cancel).await;
    assert_eq!(failed.status, Status::Failed);
    assert!(failed.worktree.is_none());
    assert!(script.requests.lock().unwrap().is_empty());
    init_git(&cwd);
    assert!(is_git_worktree(&cwd, &cancel).await);
    let clean = fleet.run(task("clean"), &cancel).await;
    assert_eq!(clean.status, Status::Done, "{}", clean.summary);
    assert_eq!(clean.cost_usd, 0.0);
    assert!(clean.commit.is_empty());
    let path = clean.worktree.unwrap();
    assert!(path.is_dir());
    let worktrees = rt.worktrees.as_ref().unwrap();
    assert!(worktrees.list().is_empty());
    assert_eq!(
        worktrees.list_from_disk(&cancel).await.unwrap()[0].path,
        path
    );
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn fleet_rejects_an_ordinary_session_before_creating_checkout() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("state"));
    let cwd = dir.0.join("repo");
    fs::create_dir(&cwd).unwrap();
    init_git(&cwd);
    let script = Script::new(vec![answer("ordinary child")]);
    let rt = SessionBuilder::new(&paths, &cwd, script.config(), Preference::Yolo, "date")
        .unwrap()
        .start(
            Storage::Create {
                store: Store::at(paths.sessions()).unwrap(),
                session: Session::new("model", "", "", false, false).unwrap(),
            },
            &CancelSource::new().1,
        )
        .await
        .unwrap();
    let (_, cancel) = CancelSource::new();
    let fleet = ManagerFleet::new(rt.subagents.as_ref().unwrap().clone(), String::new());
    let outcome = fleet.run(task("wrong session"), &cancel).await;
    assert_eq!(outcome.status, Status::Failed);
    assert!(outcome.worktree.is_none());
    assert!(script.requests.lock().unwrap().is_empty());
    assert!(
        rt.worktrees
            .as_ref()
            .unwrap()
            .list_from_disk(&cancel)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(rt.shutdown().await.is_empty());
}

struct Blocked(mpsc::UnboundedSender<()>);

impl arbitrate_llm::Provider for Blocked {
    fn name(&self) -> &str {
        "fleet-fixture"
    }

    fn chat_stream<'a>(
        &'a self,
        _: &'a arbitrate_llm::ChatRequest,
        _: watch::Receiver<bool>,
    ) -> arbitrate_llm::ProviderFuture<'a> {
        self.0.send(()).unwrap();
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn in_flight_cancel_settles_index_and_preserves_checkout() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("state"));
    let cwd = dir.0.join("repo");
    fs::create_dir(&cwd).unwrap();
    init_git(&cwd);
    let (tx, mut entered) = mpsc::unbounded_channel();
    let config = AgentConfig::new(Lane::Provider(Arc::new(Blocked(tx))), "model");
    let rt = runtime(&paths, &cwd, config).await;
    let manager = rt.subagents.as_ref().unwrap().clone();
    let (source, cancel) = CancelSource::new();
    let fleet = ManagerFleet::new(manager.clone(), "glm-5.3".into());
    let running = tokio::spawn(async move { fleet.run(task("canceled"), &cancel).await });
    tokio::time::timeout(Duration::from_secs(10), entered.recv())
        .await
        .unwrap()
        .unwrap();
    source.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome.status, Status::Failed);
    assert_eq!(
        (outcome.commit.as_str(), outcome.tokens, outcome.cost_usd),
        ("", 0, 0.0)
    );
    let path = outcome.worktree.unwrap();
    assert_eq!(
        git(&path, &["rev-parse", "HEAD"]),
        git(&cwd, &["rev-parse", "HEAD"])
    );
    assert_eq!(manager.active_count(), 0);
    let index = manager.list_project(ListFilter::default()).await.unwrap();
    assert_eq!(index.subagents.len(), 1);
    assert_eq!(index.subagents[0].reason.as_deref(), Some("canceled"));
    assert!(rt.shutdown().await.is_empty());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn in_flight_shell_cancel_reaps_process_and_preserves_checkout() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("state"));
    let cwd = dir.0.join("repo");
    fs::create_dir(&cwd).unwrap();
    init_git(&cwd);
    let head = git(&cwd, &["rev-parse", "HEAD"]);
    // The shell writes its PID after modifying the checkout. Exec keeps that
    // PID alive until cancellation while giving the fixture a finite lifetime.
    let script = bash_script(
        "set -e\n\
         printf 'interrupted\\n' > tracked\n\
         printf '%s\\n' \"$$\" > shell-pid\n\
         exec /bin/sleep 30",
    );
    let rt = runtime(&paths, &cwd, script.config()).await;
    let manager = rt.subagents.as_ref().unwrap().clone();
    let worktrees = rt.worktrees.as_ref().unwrap();
    let (source, cancel) = CancelSource::new();
    let fleet = ManagerFleet::new(manager.clone(), String::new());
    let mut running = tokio::spawn(async move { fleet.run(task("cancel shell"), &cancel).await });
    let timeout = Duration::from_secs(10);
    let started = tokio::select! {
        started = tokio::time::timeout(timeout, async {
            loop {
                if let [tree] = worktrees.list().as_slice()
                    && let Ok(raw) = fs::read_to_string(tree.path.join("shell-pid"))
                    && let Some(pid) = raw.strip_suffix('\n')
                {
                    break (tree.path.clone(), pid.parse::<u32>().unwrap());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }) => started,
        finished = &mut running => panic!("shell exited before reporting its PID: {}", finished.unwrap().summary),
    };
    let check_pid = |pid: u32| {
        assert!(pid > 1);
        Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .output()
            .unwrap()
            .status
            .success()
    };
    let was_running = started.as_ref().is_ok_and(|(_, pid)| check_pid(*pid));
    source.cancel();
    let outcome = tokio::time::timeout(timeout, running)
        .await
        .expect("shell cancellation must drain the fleet")
        .unwrap();
    let (path, pid) = started.expect("shell must report its PID before cancellation");
    assert!(was_running, "PID {pid} must be alive before cancellation");
    assert!(
        !check_pid(pid),
        "PID {pid} must be reaped before fleet returns"
    );
    assert_eq!(outcome.status, Status::Failed, "{}", outcome.summary);
    assert!(outcome.commit.is_empty());
    assert_eq!(outcome.worktree.as_deref(), Some(path.as_path()));
    assert_eq!(git(&path, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&path, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(
        fs::read_to_string(path.join("tracked")).unwrap(),
        "interrupted\n"
    );
    assert_eq!(fs::read_to_string(cwd.join("tracked")).unwrap(), "base\n");
    assert_eq!(manager.active_count(), 0);
    let index = manager.list_project(ListFilter::default()).await.unwrap();
    assert_eq!(index.subagents.len(), 1);
    assert_eq!(
        index.subagents[0].status,
        arbitrate_state::subagents::Status::Failed
    );
    assert_eq!(index.subagents[0].reason.as_deref(), Some("canceled"));
    assert!(worktrees.list().is_empty());
    let (_, inspect) = CancelSource::new();
    assert_eq!(
        worktrees.list_from_disk(&inspect).await.unwrap()[0].path,
        path
    );
    assert!(rt.shutdown().await.is_empty());
}
