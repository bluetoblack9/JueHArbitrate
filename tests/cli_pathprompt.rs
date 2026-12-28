mod support;

use arbitrate::cli::{
    is_interactive_invocation,
    pathprompt::{Options, run_with},
};
use arbitrate_core::{
    config,
    pathop::{PathopError, ValueKind, WindowsBackend, clean_windows},
};
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    io::{self, BufRead, Read},
};
use support::TempRoot;

const DIR: &str = r"\\Host\Share\..\bin\K";

#[derive(Default)]
struct Backend {
    calls: RefCell<Vec<&'static str>>,
    normalizations: Cell<usize>,
    user: Option<String>,
    process: Option<String>,
    concurrent_user: bool,
    fail_read: bool,
    fail_write: bool,
    fail_process: bool,
}

impl WindowsBackend for Backend {
    fn abs(&self, dir: &str) -> Result<String, PathopError> {
        self.normalizations.set(self.normalizations.get() + 1);
        Ok(clean_windows(dir))
    }

    fn read_user_path(&self) -> Result<Option<(String, ValueKind)>, PathopError> {
        let mut calls = self.calls.borrow_mut();
        let second_read = calls.contains(&"user read");
        calls.push("user read");
        if self.fail_read {
            return Err(PathopError::Backend("test read failure".into()));
        }
        let user = if second_read && self.concurrent_user {
            Some(r"\\host\share\BIN\k".into())
        } else {
            self.user.clone()
        };
        Ok(user.map(|path| (path, ValueKind::Sz)))
    }

    fn write_user_path(&mut self, value: &str, _: ValueKind) -> Result<(), PathopError> {
        self.calls.get_mut().push("user write");
        if self.fail_write {
            return Err(PathopError::Backend("test write failure".into()));
        }
        self.user = Some(value.into());
        Ok(())
    }

    fn process_path(&self) -> Option<OsString> {
        self.calls.borrow_mut().push("process read");
        self.process.as_ref().map(Into::into)
    }

    fn set_process_path(&mut self, value: &str) -> io::Result<()> {
        self.calls.get_mut().push("process write");
        if self.fail_process {
            return Err(io::Error::other("test process failure"));
        }
        self.process = Some(value.into());
        Ok(())
    }

    fn env(&self, _: &str) -> Option<String> {
        None
    }
    fn broadcast(&mut self) {
        self.calls.get_mut().push("broadcast");
    }
}

fn route(args: &[&str], tty: bool) -> bool {
    is_interactive_invocation(
        &args.iter().map(|arg| (*arg).into()).collect::<Vec<_>>(),
        tty,
    )
}

#[test]
fn path_prompt_uses_real_interactive_routes() {
    assert!(route(&[], true));
    assert!(route(&["--no-save", "--theme=DARK"], true));
    assert!(!route(&[], false));
    for args in [
        &["--help"][..],
        &["-h"],
        &["--bogus"],
        &["--json"],
        &["-p", "hello"],
        &["--yolo", "--plan"],
        &["--theme=blue"],
        &["--rpc"],
        &["--benchmark=sample"],
        &["--dream"],
        &["--list"],
        &["--version"],
        &["--install"],
        &["--upgrade"],
        &["--upgrade-force"],
        &["--upgrade-dry-run"],
        &["--upgrade-check"],
        &["skill"],
        &["memory"],
        &["session"],
        &["checkpoint"],
        &["undo"],
        &["redo"],
        &["hooks"],
        &["worktree"],
        &["cron"],
        &["agents"],
        &["keys"],
        &["serve"],
        &["acp"],
        &["goal"],
        &["autopilot"],
    ] {
        assert!(!route(args, true), "{args:?}");
    }
}

fn invoke(
    options: Options<'_>,
    mut reply: &[u8],
    backend: &mut Backend,
) -> (Result<(), config::ConfigError>, String) {
    let mut output = Vec::new();
    let result = run_with(options, &mut reply, &mut output, || false, backend);
    (result, String::from_utf8(output).unwrap())
}

#[test]
fn prompt_guards_leave_config_byte_for_byte() {
    let root = TempRoot::new("pathprompt-guards");
    let path = root.path.join("config.json");
    let options = Options {
        is_windows: true,
        interactive: route(&[], true),
        stdin_is_terminal: true,
        no_save: false,
        config_path: &path,
        executable_dir: Some(DIR),
    };
    let mut backend = Backend::default();
    for options in [
        Options {
            no_save: true,
            ..options
        },
        Options {
            is_windows: false,
            ..options
        },
        Options {
            interactive: route(&["--version"], true),
            ..options
        },
        Options {
            stdin_is_terminal: false,
            ..options
        },
        Options {
            executable_dir: None,
            ..options
        },
    ] {
        let (result, output) = invoke(options, b"yes\n", &mut backend);
        result.unwrap();
        assert!(output.is_empty());
        assert!(!path.exists());
    }
    for (data, options) in [
        (
            b"{}".as_slice(),
            Options {
                no_save: true,
                ..options
            },
        ),
        (b"invalid", options),
        (br#"{"schema_version":99}"#, options),
        (br#"{"path_prompt_done":true}"#, options),
    ] {
        std::fs::write(&path, data).unwrap();
        let (result, output) = invoke(options, b"yes\n", &mut backend);
        result.unwrap();
        assert!(output.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), data);
    }
    assert!(backend.calls.borrow().is_empty());
    assert_eq!(backend.normalizations.get(), 0);
}

#[test]
fn either_existing_path_entry_marks_done_without_prompting() {
    let root = TempRoot::new("pathprompt-existing");
    let entry = r"\\host\share\BIN\k";
    for (label, user, process, calls) in [
        ("user", Some(entry), None, &["user read"][..]),
        (
            "process",
            None,
            Some(entry),
            &["user read", "process read"][..],
        ),
    ] {
        let path = root.path.join(label);
        let mut backend = Backend {
            user: user.map(Into::into),
            process: process.map(Into::into),
            ..Backend::default()
        };
        let (result, output) = invoke(
            Options {
                is_windows: true,
                interactive: route(&[], true),
                stdin_is_terminal: true,
                no_save: false,
                config_path: &path,
                executable_dir: Some(DIR),
            },
            b"",
            &mut backend,
        );
        result.unwrap();
        assert!(output.is_empty());
        assert_eq!(*backend.calls.borrow(), calls);
        assert!(config::load_from(&path).unwrap().path_prompt_done);
    }
}

#[test]
fn confirmation_updates_path_without_broadcast_and_preserves_wizard_config() {
    let root = TempRoot::new("pathprompt-confirm");
    for (idx, (concurrent, reply)) in [
        (false, b"YeS\n".as_slice()),
        (true, b"y\r\n".as_slice()),
        (false, b"  y  \r\n".as_slice()),
    ]
    .into_iter()
    .enumerate()
    {
        let path = root.path.join(format!("{idx}-{concurrent}.json"));
        std::fs::write(&path, br#"{"default_provider":"fixture","providers":{"fixture":{"api_key":"synthetic-key"}}}"#).unwrap();
        let mut expected = config::load_from(&path).unwrap();
        assert_eq!(expected.providers["fixture"].api_key, "synthetic-key");
        expected.path_prompt_done = true;
        let mut backend = Backend {
            concurrent_user: concurrent,
            ..Backend::default()
        };
        let options = Options {
            is_windows: true,
            interactive: route(&[], true),
            stdin_is_terminal: true,
            no_save: false,
            config_path: &path,
            executable_dir: Some(DIR),
        };
        let (result, output) = invoke(options, reply, &mut backend);
        result.unwrap();
        assert!(output.contains("arbitrate") && output.contains("[Y/n]"));
        assert!(output.contains("Restart your terminal"));
        let mut calls = vec!["user read", "process read", "user read", "process read"];
        if !concurrent {
            calls.push("user write");
        }
        calls.push("process write");
        assert_eq!(*backend.calls.borrow(), calls);
        assert_eq!(backend.process.as_deref(), Some(r"\\Host\Share\bin\K"));
        assert_eq!(config::load_from(&path).unwrap(), expected);
        let (result, output) = invoke(options, b"yes\n", &mut backend);
        result.unwrap();
        assert!(output.is_empty());
        assert_eq!(*backend.calls.borrow(), calls);
    }
}

struct FailedInput;
impl Read for FailedInput {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("read failure"))
    }
}
impl BufRead for FailedInput {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        Err(io::Error::other("read failure"))
    }
    fn consume(&mut self, _: usize) {}
}

#[test]
fn only_a_successfully_scanned_reply_marks_done() {
    let root = TempRoot::new("pathprompt-reply");
    let path = root.path.join("config.json");
    let options = Options {
        is_windows: true,
        interactive: route(&[], true),
        stdin_is_terminal: true,
        no_save: false,
        config_path: &path,
        executable_dir: Some(DIR),
    };
    let mut backend = Backend::default();
    for answer in [b"\n".as_slice(), b"\r\n", b"", b"yes please\n", b"y n\r\n"] {
        let (result, output) = invoke(options, answer, &mut backend);
        result.unwrap();
        assert!(output.contains("[Y/n]"));
        assert!(!path.exists());
    }
    run_with(
        options,
        &mut FailedInput,
        &mut Vec::new(),
        || false,
        &mut backend,
    )
    .unwrap();
    assert!(!path.exists());
    let checks = Cell::new(0);
    run_with(
        options,
        &mut b"yes\n".as_slice(),
        &mut Vec::new(),
        || {
            checks.set(checks.get() + 1);
            checks.get() > 1
        },
        &mut backend,
    )
    .unwrap();
    assert!(!path.exists());
    let (result, output) = invoke(options, b"other\n", &mut backend);
    result.unwrap();
    assert!(output.contains("[Y/n]"));
    assert!(config::load_from(&path).unwrap().path_prompt_done);
    assert!(
        !backend
            .calls
            .borrow()
            .iter()
            .any(|call| call.ends_with("write") || *call == "broadcast")
    );
}

#[test]
fn path_failures_warn_and_keep_any_committed_user_write() {
    let root = TempRoot::new("pathprompt-errors");
    let path = root.path.join("config.json");
    let options = Options {
        is_windows: true,
        interactive: route(&[], true),
        stdin_is_terminal: true,
        no_save: false,
        config_path: &path,
        executable_dir: Some(DIR),
    };
    let mut backend = Backend {
        fail_read: true,
        ..Backend::default()
    };
    let (result, output) = invoke(options, b"yes\n", &mut backend);
    result.unwrap();
    assert!(output.contains("warning: could not read user PATH"));
    assert_eq!(*backend.calls.borrow(), ["user read"]);
    assert!(!path.exists());

    let mut backend = Backend {
        fail_write: true,
        ..Backend::default()
    };
    let (result, output) = invoke(options, b"yes\n", &mut backend);
    result.unwrap();
    assert!(output.contains("warning: could not add to PATH"));
    assert_eq!(backend.user, None);
    assert_eq!(backend.process, None);
    assert!(config::load_from(&path).unwrap().path_prompt_done);

    std::fs::remove_file(&path).unwrap();
    let mut backend = Backend {
        fail_process: true,
        ..Backend::default()
    };
    let (result, output) = invoke(options, b"yes\n", &mut backend);
    result.unwrap();
    assert!(output.contains("warning: could not add to PATH"));
    assert_eq!(backend.user.as_deref(), Some(r"\\Host\Share\bin\K"));
    assert!(config::load_from(&path).unwrap().path_prompt_done);
}

#[test]
fn configuration_save_failure_reaches_caller() {
    let root = TempRoot::new("pathprompt-save-error");
    let path = root.path.join("config.json");
    let options = Options {
        is_windows: true,
        interactive: route(&[], true),
        stdin_is_terminal: true,
        no_save: false,
        config_path: &path,
        executable_dir: Some(DIR),
    };
    let checks = Cell::new(0);
    let result = run_with(
        options,
        &mut b"no\n".as_slice(),
        &mut Vec::new(),
        || {
            checks.set(checks.get() + 1);
            if checks.get() == 2 {
                std::fs::create_dir(&path).unwrap();
            }
            false
        },
        &mut Backend::default(),
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn no_save_probes_and_captures_without_changing_protected_trees() {
    use arbitrate::upgrade::CheckCache;
    use arbitrate_tools::cancel::CancelSource;
    use arbitrate_tui::{
        clipimage::{GrabOptions, grab},
        ports::ReleaseInfo,
    };
    use support::snapshot_tree;

    let fixture_root = TempRoot::new("no-save-clipboard-fixture");
    let executable = fixture_root
        .path
        .join(format!("clipboard-child{}", std::env::consts::EXE_SUFFIX));
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/arbitrate-tui/tests/fixtures/clipboard_child.rs");
    let output =
        std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .args(["--edition", "2024"])
            .arg(fixture)
            .arg("-o")
            .arg(&executable)
            .output()
            .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Keep macOS first launch of the fresh fixture outside the clipboard deadline.
    #[cfg(target_os = "macos")]
    assert!(
        std::process::Command::new(&executable)
            .arg("empty-text")
            .status()
            .unwrap()
            .success()
    );

    let expired = br#"{"schema_version":1,"channel_owner":"demo","channel_repo":"app","checked_at":1,"latest_tag":"v1.1.0"}"#;
    let obsolete = br#"{"schema_version":1,"channel_owner":"demo","channel_repo":"app","checked_at":"2099-01-01T00:00:00Z","latest_tag":"v9.9.9"}"#;
    for cache_fixture in [None, Some(expired.as_slice()), Some(obsolete.as_slice())] {
        let root = TempRoot::new("no-save-combined");
        let home = root.path.join(".arbitrate");
        let project_data = root.path.join("project/.arbitrate");
        let sessions = root.path.join("sessions-override");
        let protected = [home.clone(), sessions, project_data];
        let legacy_home = root.path.join(".seek");
        let legacy_project = root.path.join("project/.seek");
        let legacy = [&legacy_home, &legacy_project];
        for dir in legacy {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(
                dir.join("upgrade-check.json"),
                br#"{"checked_at":"2099-01-01T00:00:00Z","latest_tag":"v9.9.9"}"#,
            )
            .unwrap();
            std::fs::write(dir.join("config.json"), br#"{"path_prompt_done":true}"#).unwrap();
        }
        let legacy_before = legacy.map(|dir| snapshot_tree(dir));
        let config_path = home.join("config.json");
        if let Some(cache_fixture) = cache_fixture {
            for dir in &protected {
                std::fs::create_dir_all(dir).unwrap();
                std::fs::write(dir.join("sentinel"), b"preserve these bytes\0").unwrap();
            }
            std::fs::write(&config_path, br#"{"default_provider":"fixture"}"#).unwrap();
            std::fs::write(home.join("upgrade-check.json"), cache_fixture).unwrap();
        }
        let before = protected.each_ref().map(|dir| snapshot_tree(dir));
        let temp_root = root.path.join("temporary");
        std::fs::create_dir(&temp_root).unwrap();
        std::fs::write(temp_root.join("sentinel"), b"preserve temp sibling").unwrap();

        let args = ["--no-save".into()];
        let no_save = arbitrate::cli::args::Flags::parse(&args).unwrap().no_save;
        let (_source, signal) = CancelSource::new();
        let cache = CheckCache::new(Some(home.clone()), "demo", "app", no_save);
        assert_eq!(
            cache.load().is_some(),
            cache_fixture == Some(expired.as_slice())
        );
        let probes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = probes.clone();
        let update = cache
            .probe_with("1.0.0", false, signal.clone(), || async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(Some(ReleaseInfo {
                    tag: "v2.0.0".into(),
                    version: "2.0.0".into(),
                    notes: String::new(),
                }))
            })
            .await;
        assert_eq!(update.as_deref(), Some("v2.0.0"));
        assert_eq!(probes.load(std::sync::atomic::Ordering::Relaxed), 1);

        let image = grab(
            &signal,
            GrabOptions {
                command: vec![executable.clone().into_os_string(), "image".into()],
                cache_dir: home.join("cache"),
                no_save,
                temp_root: Some(temp_root.clone()),
                protected_dirs: protected.to_vec(),
            },
        )
        .await
        .unwrap();
        let leaf = temp_root
            .join("arbitrate-clipboard")
            .canonicalize()
            .unwrap();
        assert_eq!(image.canonicalize().unwrap().parent(), Some(leaf.as_path()));
        assert_eq!(std::fs::read(&image).unwrap(), b"fake png");
        assert_eq!(
            std::fs::read(temp_root.join("sentinel")).unwrap(),
            b"preserve temp sibling"
        );
        assert_eq!(std::fs::read_dir(&temp_root).unwrap().count(), 2);
        assert_eq!(std::fs::read_dir(&leaf).unwrap().count(), 1);

        let mut backend = Backend::default();
        let (result, output) = invoke(
            Options {
                is_windows: true,
                interactive: is_interactive_invocation(&args, true),
                stdin_is_terminal: true,
                no_save,
                config_path: &config_path,
                executable_dir: Some(DIR),
            },
            b"yes\n",
            &mut backend,
        );
        result.unwrap();
        assert!(output.is_empty());
        assert!(backend.calls.borrow().is_empty());
        assert_eq!(backend.normalizations.get(), 0);
        assert_eq!(protected.each_ref().map(|dir| snapshot_tree(dir)), before);
        assert_eq!(legacy.map(|dir| snapshot_tree(dir)), legacy_before);
    }
}
