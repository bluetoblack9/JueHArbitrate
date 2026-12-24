mod support;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use arbitrate::cli::subcommands::run_captured;
use serde_json::Value;
use support::TempRoot;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct IsolatedEnv {
    _lock: MutexGuard<'static, ()>,
    _root: TempRoot,
    prev_cwd: PathBuf,
    prev_seek_home: Option<std::ffi::OsString>,
    project: PathBuf,
}

impl IsolatedEnv {
    fn enter(tag: &str) -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = TempRoot::new(tag);
        let project = root.project_canonical("project");
        let user = root.user_root();
        let prev_cwd = std::env::current_dir().expect("capture cwd");
        let prev_seek_home = std::env::var_os("SEEK_HOME");
        // Safety: serialized by ENV_LOCK across in-process tests in this binary.
        unsafe {
            std::env::set_var("SEEK_HOME", &user);
        }
        std::env::set_current_dir(&project).expect("switch cwd");
        Self {
            _lock: lock,
            _root: root,
            prev_cwd,
            prev_seek_home,
            project,
        }
    }

    fn project(&self) -> &Path {
        &self.project
    }
}

impl Drop for IsolatedEnv {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.prev_cwd);
        // Safety: serialized by ENV_LOCK across in-process tests in this binary.
        unsafe {
            match &self.prev_seek_home {
                Some(val) => std::env::set_var("SEEK_HOME", val),
                None => std::env::remove_var("SEEK_HOME"),
            }
        }
    }
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|v| (*v).to_owned()).collect()
}

fn block_on<F: Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build runtime")
        .block_on(fut)
}

fn assert_send<F: Future + Send>(_: &F) {}

#[test]
fn run_captured_futures_are_send() {
    let list_args = s(&["list"]);
    let check_args = s(&["check", "--event", "pre_tool"]);

    let hooks_list_fut = run_captured("hooks", &list_args);
    assert_send(&hooks_list_fut);

    let hooks_check_fut = run_captured("hooks", &check_args);
    assert_send(&hooks_check_fut);

    let skill_fut = run_captured("skill", &list_args);
    assert_send(&skill_fut);

    let memory_fut = run_captured("memory", &list_args);
    assert_send(&memory_fut);

    let agents_fut = run_captured("agents", &list_args);
    assert_send(&agents_fut);

    let unsupported_fut = run_captured("session", &list_args);
    assert_send(&unsupported_fut);
}

#[test]
fn memory_hooks_and_skill_capture_normal_help_and_invalid_flag_output() {
    let _env = IsolatedEnv::enter("buffered-capture");

    block_on(async {
        // Unsupported verb: does not call fail/stub, returns error tuple.
        let (out, err, res) = run_captured("session", &s(&["list"])).await;
        assert!(out.is_empty(), "out={out:?}");
        assert!(err.is_empty(), "err={err:?}");
        assert_eq!(res.as_deref(), Some("unsupported subcommand \"session\""));

        // --- memory ---
        let (out, err, res) = run_captured("memory", &[]).await;
        assert!(
            out.contains("Usage: arbitrate memory <verb> [args]"),
            "{out}"
        );
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("memory", &s(&["--help"])).await;
        assert!(
            out.contains("Usage: arbitrate memory <verb> [args]"),
            "{out}"
        );
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("memory", &s(&["list", "--help"])).await;
        assert!(out.is_empty(), "{out}");
        assert!(err.contains("Usage of memory list:"), "{err}");
        assert_eq!(res.as_deref(), Some("flag: help requested"));

        let (out, err, res) = run_captured("memory", &s(&["list"])).await;
        assert_eq!(out, "no memory entries\n");
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured(
            "memory",
            &s(&[
                "add",
                "alpha-entry",
                "-tagline",
                "short summary",
                "-content",
                "full body",
                "-tags",
                "t1,t2",
            ]),
        )
        .await;
        assert_eq!(out, "added \"alpha-entry\" to project memory\n");
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("memory", &s(&["list"])).await;
        assert!(out.contains("alpha-entry"), "{out}");
        assert!(out.contains("short summary"), "{out}");
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("memory", &s(&["show", "alpha-entry"])).await;
        assert!(out.contains("Name:      alpha-entry"), "{out}");
        assert!(out.contains("Tagline:   short summary"), "{out}");
        assert!(out.contains("Tags:      t1, t2"), "{out}");
        assert!(out.contains("full body"), "{out}");
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        // ux_error: writes stderr, returns Ok(()) -> error == None
        let (out, err, res) = run_captured("memory", &s(&["show", "nonexistent"])).await;
        assert!(out.is_empty(), "{out}");
        assert_eq!(err, "memory: entry \"nonexistent\" not found\n");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("memory", &s(&["list", "--bogus"])).await;
        assert!(out.is_empty(), "{out}");
        assert!(
            err.starts_with("flag provided but not defined: -bogus\nUsage of memory list:"),
            "{err}"
        );
        assert_eq!(
            res.as_deref(),
            Some("flag provided but not defined: -bogus")
        );

        let (out, err, res) = run_captured("memory", &s(&["wat"])).await;
        assert!(
            out.contains("Usage: arbitrate memory <verb> [args]"),
            "{out}"
        );
        assert_eq!(err, "memory: unknown verb \"wat\"\n");
        assert_eq!(res.as_deref(), Some("unknown verb \"wat\""));

        // --- hooks ---
        let (out, err, res) = run_captured("hooks", &[]).await;
        assert!(
            out.contains("Usage: arbitrate hooks <verb> [args]"),
            "{out}"
        );
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("hooks", &s(&["--help"])).await;
        assert!(
            out.contains("Usage: arbitrate hooks <verb> [args]"),
            "{out}"
        );
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("hooks", &s(&["list", "--help"])).await;
        assert!(out.is_empty(), "{out}");
        assert!(err.contains("Usage of hooks list:"), "{err}");
        assert_eq!(res.as_deref(), Some("flag: help requested"));

        let (out, err, res) = run_captured("hooks", &s(&["audit", "--help"])).await;
        assert!(out.is_empty(), "{out}");
        assert!(err.contains("Usage of hooks audit:"), "{err}");
        assert_eq!(res.as_deref(), Some("flag: help requested"));

        let (out, err, res) = run_captured("hooks", &s(&["list"])).await;
        assert_eq!(out, "no hooks configured\n");
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("hooks", &s(&["trust"])).await;
        assert_eq!(out, "no trusted projects\n");
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("hooks", &s(&["audit"])).await;
        assert_eq!(out, "no audit entries\n");
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("hooks", &s(&["audit", "--since=notaduration"])).await;
        assert!(out.is_empty(), "{out}");
        assert!(
            err.contains("invalid value \"notaduration\" for flag -since:")
                && err.contains("Usage of hooks audit:"),
            "{err}"
        );
        assert!(
            res.as_deref()
                .is_some_and(|e| e.contains("invalid value \"notaduration\" for flag -since:")),
            "{res:?}"
        );

        let (out, err, res) = run_captured("hooks", &s(&["list", "--bogus"])).await;
        assert!(out.is_empty(), "{out}");
        assert!(
            err.starts_with("flag provided but not defined: -bogus\nUsage of hooks list:"),
            "{err}"
        );
        assert_eq!(
            res.as_deref(),
            Some("flag provided but not defined: -bogus")
        );

        let (out, err, res) = run_captured("hooks", &s(&["wat"])).await;
        assert!(
            out.contains("Usage: arbitrate hooks <verb> [args]"),
            "{out}"
        );
        assert_eq!(err, "hooks: unknown verb \"wat\"\n");
        assert_eq!(res.as_deref(), Some("unknown verb \"wat\""));

        // Diagnostic-only / ux_error branches returning Ok(())
        let (out, err, res) = run_captured("hooks", &s(&["check"])).await;
        assert!(out.is_empty(), "{out}");
        assert_eq!(
            err,
            "usage: arbitrate hooks check --event <e> [--tool <t>]\n"
        );
        assert_eq!(res, None);

        let (out, err, res) =
            run_captured("hooks", &s(&["check", "--event", "unknown_event"])).await;
        assert!(out.is_empty(), "{out}");
        assert_eq!(err, "hooks: unknown event \"unknown_event\"\n");
        assert_eq!(res, None);

        // --- skill ---
        let (out, err, res) = run_captured("skill", &[]).await;
        assert!(
            out.contains("arbitrate skill — manage installed skill packages"),
            "{out}"
        );
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("skill", &s(&["--help"])).await;
        assert!(
            out.contains("arbitrate skill — manage installed skill packages"),
            "{out}"
        );
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("skill", &s(&["list", "--help"])).await;
        assert!(out.is_empty(), "{out}");
        assert_eq!(
            err,
            "Usage: arbitrate skill list [--source project|user|builtin|other] [--json]\n"
        );
        assert_eq!(res.as_deref(), Some("flag: help requested"));

        let (out, err, res) = run_captured("skill", &s(&["stats", "--help"])).await;
        assert!(out.is_empty(), "{out}");
        assert!(err.starts_with("Usage: arbitrate skill stats"), "{err}");
        assert!(err.ends_with("  --json             Emit JSON\n"), "{err}");
        assert!(
            !err.ends_with("\n\n"),
            "parse_leaf_with must not add extra newline: {err:?}"
        );
        assert_eq!(res.as_deref(), Some("flag: help requested"));

        let (out, err, res) = run_captured("skill", &s(&["list"])).await;
        assert!(!out.is_empty(), "{out}");
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);

        let (out, err, res) = run_captured("skill", &s(&["list", "--json"])).await;
        assert!(err.is_empty(), "{err}");
        assert_eq!(res, None);
        assert!(
            out.ends_with('\n'),
            "json output must end with newline: {out:?}"
        );
        let parsed: Value = serde_json::from_str(&out).expect("valid JSON from skill list --json");
        assert!(parsed.is_array(), "expected JSON array, got {parsed}");

        let (out, err, res) = run_captured("skill", &s(&["list", "--bogus"])).await;
        assert!(out.is_empty(), "{out}");
        assert_eq!(
            err,
            "flag provided but not defined: -bogus\nUsage: arbitrate skill list [--source project|user|builtin|other] [--json]\n"
        );
        assert_eq!(
            res.as_deref(),
            Some("flag provided but not defined: -bogus")
        );

        let (out, err, res) = run_captured("skill", &s(&["wat"])).await;
        assert!(out.is_empty(), "{out}");
        assert!(err.is_empty(), "{err}");
        assert_eq!(
            res.as_deref(),
            Some("unknown skill subcommand \"wat\" (try `arbitrate skill help`)")
        );

        let (out, err, res) = run_captured("skill", &s(&["status", "nonexistent"])).await;
        assert!(out.is_empty(), "{out}");
        assert!(err.is_empty(), "{err}");
        assert_eq!(
            res.as_deref(),
            Some("status: skill \"nonexistent\" not loaded")
        );

        let (out, err, res) = run_captured("skill", &s(&["status"])).await;
        assert!(out.is_empty(), "{out}");
        assert_eq!(err, "Usage: arbitrate skill status [--json] <name>\n");
        assert_eq!(
            res.as_deref(),
            Some("status: exactly one <name> is required")
        );
    });
}

#[test]
fn buffered_subcommands_do_not_leak_to_process_stdio_child() {
    if std::env::var_os("ARBITRATE_BUFFERED_LEAK_CHILD").is_none() {
        return;
    }
    let out_path = PathBuf::from(
        std::env::var_os("ARBITRATE_BUFFERED_LEAK_OUT").expect("ARBITRATE_BUFFERED_LEAK_OUT"),
    );
    let env = IsolatedEnv::enter("buffered-leak-child");
    let project_hooks = env.project().join(".arbitrate");
    std::fs::create_dir_all(&project_hooks).unwrap();
    // Write malformed hooks.toml to trigger diagnostic stderr during `hooks list` without touching real stdio.
    std::fs::write(project_hooks.join("hooks.toml"), "not valid = [toml\n").unwrap();

    let report = block_on(async {
        let cases: Vec<(&str, Vec<String>)> = vec![
            ("skill", s(&["list", "--json"])),
            ("skill", s(&["--help"])),
            ("skill", s(&["list", "--bogus"])),
            ("skill", s(&["status", "missing-skill"])),
            ("skill", s(&["status"])),
            ("memory", s(&["list"])),
            ("memory", s(&["--help"])),
            ("memory", s(&["list", "--bogus"])),
            ("memory", s(&["show", "missing-entry"])),
            ("hooks", s(&["list"])),
            ("hooks", s(&["--help"])),
            ("hooks", s(&["list", "--bogus"])),
            ("hooks", s(&["wat"])),
        ];
        let mut records = Vec::with_capacity(cases.len());
        for (verb, args) in cases {
            let (stdout, stderr, error) = run_captured(verb, &args).await;
            records.push(serde_json::json!({
                "verb": verb,
                "args": args,
                "stdout": stdout,
                "stderr": stderr,
                "error": error,
            }));
        }
        serde_json::to_string_pretty(&records).unwrap()
    });
    std::fs::write(&out_path, report).unwrap();
}

#[test]
fn buffered_subcommands_do_not_leak_to_process_stdio() {
    let temp = TempRoot::new("buffered-leak-parent");
    let out_file = temp.path.join("captured-report.json");
    let exe = std::env::current_exe().expect("current test binary");

    let output = Command::new(exe)
        // Other tests temporarily change the process cwd and remove it on drop.
        .current_dir(&temp.path)
        .args([
            "--exact",
            "buffered_subcommands_do_not_leak_to_process_stdio_child",
            "--nocapture",
        ])
        .env("ARBITRATE_BUFFERED_LEAK_CHILD", "1")
        .env("ARBITRATE_BUFFERED_LEAK_OUT", &out_file)
        .output()
        .expect("spawn child test");

    let child_stdout = String::from_utf8_lossy(&output.stdout);
    let child_stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "child failed: status={:?}\nstdout={child_stdout}\nstderr={child_stderr}",
        output.status
    );

    let raw = std::fs::read_to_string(&out_file).expect("read child report");
    let records: Vec<Value> = serde_json::from_str(&raw).expect("parse child report");
    assert_eq!(records.len(), 13);
    for rec in &records {
        let stdout = rec["stdout"].as_str().unwrap();
        let stderr = rec["stderr"].as_str().unwrap();
        let error = rec["error"].as_str();
        assert!(
            !stdout.is_empty() || !stderr.is_empty() || error.is_some(),
            "expected non-empty captured result for {rec}"
        );
    }

    // Verify zero leakage to real stdout/stderr (excluding Rust test harness lines).
    let non_harness_stdout: Vec<&str> = child_stdout
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty()
                && trimmed != "running 1 test"
                && !trimmed
                    .starts_with("test buffered_subcommands_do_not_leak_to_process_stdio_child ...")
                && !trimmed.starts_with("test result: ok.")
        })
        .collect();
    let non_harness_stderr: Vec<&str> = child_stderr
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();

    assert!(
        non_harness_stdout.is_empty(),
        "unexpected leakage on real stdout: {non_harness_stdout:?}\nfull stdout:\n{child_stdout}"
    );
    assert!(
        non_harness_stderr.is_empty(),
        "unexpected leakage on real stderr: {non_harness_stderr:?}\nfull stderr:\n{child_stderr}"
    );
}

#[test]
fn captured_draft_show_keeps_the_empty_diff_line_for_identical_text() {
    let _env = IsolatedEnv::enter("buffered-draft-show");
    let skills = _env.project().join(".arbitrate/skills");
    let drafts = PathBuf::from(std::env::var_os("SEEK_HOME").unwrap()).join("skills/.drafts");
    for (path, name) in [(skills, "existing"), (drafts, "incoming")] {
        let path = path.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: 壱弐参肆伍陸漆捌玖拾\n---\n壱弐参\n"),
        )
        .unwrap();
    }

    let (out, err, res) = block_on(run_captured("skill", &s(&["drafts", "show", "incoming"])));
    assert_eq!(res, None);
    assert!(err.is_empty(), "{err}");
    assert!(
        // Eight description trigrams match, while the normalized boundary
        // adds three distinct trigrams and the body only repeats one.
        out.ends_with("\nnearest installed skill: existing (similarity 0.73)\n\n"),
        "{out}"
    );
}
