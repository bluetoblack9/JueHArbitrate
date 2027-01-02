use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::OnceLock,
};

use crate::serve_process::bounded_output;

use super::{LABEL, asset};

struct Fixture {
    root: tempfile::TempDir,
    home: PathBuf,
    bin: PathBuf,
    log: PathBuf,
    script: PathBuf,
    plist: PathBuf,
    events: PathBuf,
    stage: PathBuf,
}

fn mock_program() -> &'static [u8] {
    static MOCK: OnceLock<Vec<u8>> = OnceLock::new();
    MOCK.get_or_init(|| {
        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("fixture");
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/serve_deploy_mock.rs");
        let output = bounded_output(
            Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
                .arg(source)
                .arg("-o")
                .arg(&program),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        fs::read(program).unwrap()
    })
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let bin = home.join(".local/bin/arbitrate");
        let log = home.join("Library/Logs/arbitrate-serve.log");
        let script = root.path().join("scripts/install-serve.sh");
        let plist = home.join(format!("Library/LaunchAgents/{LABEL}.plist"));
        let events = root.path().join("events");
        let stage = root.path().join("stage");
        for directory in [
            root.path().join("tools"),
            root.path().join("deploy"),
            stage.clone(),
            script.parent().unwrap().into(),
            bin.parent().unwrap().into(),
        ] {
            fs::create_dir_all(directory).unwrap();
        }
        let source_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install-serve.sh");
        fs::copy(source_script, &script).expect("installer script must exist");
        assert_ne!(mode(&script) & 0o111, 0, "installer is executable");
        fs::write(
            root.path().join("deploy/arbitrate-serve.plist"),
            asset("deploy/arbitrate-serve.plist"),
        )
        .unwrap();
        for path in [root.path().join("tools/launchctl"), bin.clone()] {
            fs::write(&path, mock_program()).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self {
            root,
            home,
            bin,
            log,
            script,
            plist,
            events,
            stage,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.script);
        command
            .env_clear()
            .env("HOME", &self.home)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.path().join("tools").display()),
            )
            .env("TMPDIR", &self.stage)
            .env("FIXTURE_EVENTS", &self.events)
            .env("FIXTURE_LOG", &self.log)
            .env("FIXTURE_STATE", self.root.path().join("loaded"))
            .args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        bounded_output(&mut self.command(args))
    }

    fn events(&self) -> String {
        fs::read_to_string(&self.events).unwrap_or_default()
    }

    fn assert_clean_stage(&self) {
        assert!(fs::read_dir(&self.stage).unwrap().next().is_none());
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn success(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn installs_with_defaults_replaces_then_uninstalls_preserving_log() {
    let fixture = Fixture::new();
    success(fixture.run(&[]));
    assert_eq!(mode(&fixture.log), 0o600);
    let rendered = fs::read_to_string(&fixture.plist).unwrap();
    assert_eq!(
        super::plist_arguments(&rendered),
        [fixture.bin.to_str().unwrap(), "serve", "--frontend=web"]
    );
    assert_eq!(fixture.events(), "version\nlist\nload 600\nlist\n");
    assert!(success(fixture.run(&["status"])).contains(LABEL));
    fs::write(&fixture.log, "private startup URL").unwrap();
    fs::set_permissions(&fixture.log, fs::Permissions::from_mode(0o644)).unwrap();
    success(fixture.run(&["install"]));
    assert!(
        fixture
            .events()
            .ends_with("version\nunload\nlist\nload 600\nlist\n")
    );
    assert_eq!(
        fs::read_to_string(&fixture.log).unwrap(),
        "private startup URL"
    );
    success(fixture.run(&["uninstall"]));
    assert!(!fixture.plist.exists());
    assert_eq!(
        fs::read_to_string(&fixture.log).unwrap(),
        "private startup URL"
    );
    assert!(!fixture.run(&["status"]).status.success());
    fixture.assert_clean_stage();
}

#[test]
fn renders_custom_xml_paths_and_dry_runs_leave_home_untouched() {
    let fixture = Fixture::new();
    let executable = fixture.home.join("custom &<> '\" @ \\ {{SEEK_LOG}}");
    let log = fixture.home.join("log &<> '\" @ \\");
    fs::copy(&fixture.bin, &executable).unwrap();
    let make_command = |arguments: &[&str]| {
        let mut command = fixture.command(arguments);
        command
            .env("SEEK_BIN", &executable)
            .env("SEEK_LOG", &log)
            .env("FIXTURE_LOG", &log);
        command
    };
    let preview = success(bounded_output(&mut make_command(&["install", "--dry-run"])));
    assert!(preview.contains("custom &amp;&lt;&gt;"));
    assert_eq!(fixture.events(), "version\n");
    assert!(!fixture.plist.exists());
    assert!(!log.exists());
    success(bounded_output(&mut make_command(&["install"])));
    let decoded = bounded_output(
        Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(&fixture.plist),
    );
    let json: serde_json::Value = serde_json::from_str(&success(decoded)).unwrap();
    assert_eq!(json["ProgramArguments"][0], executable.to_str().unwrap());
    assert_eq!(json["StandardOutPath"], log.to_str().unwrap());
    assert_eq!(json["StandardErrorPath"], log.to_str().unwrap());
    let events = fixture.events();
    fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
    success(bounded_output(&mut make_command(&[
        "uninstall",
        "--dry-run",
    ])));
    assert_eq!(mode(&log), 0o644);
    assert!(fixture.plist.is_file());
    assert_eq!(fixture.events(), events);
    fixture.assert_clean_stage();
}

#[test]
fn uninstalls_loaded_job_by_label_when_plist_is_missing() {
    let fixture = Fixture::new();
    success(fixture.run(&["install"]));
    fs::remove_file(&fixture.plist).unwrap();
    success(fixture.run(&["uninstall"]));
    assert!(fixture.events().ends_with("list\nremove\nlist\n"));
    assert!(!fixture.run(&["status"]).status.success());
    assert!(fixture.log.is_file());
}

#[test]
fn rejects_invalid_requests_before_touching_the_old_job() {
    let fixture = Fixture::new();
    success(fixture.run(&["install"]));
    let valid_plist = fs::read(&fixture.plist).unwrap();
    for arguments in [
        &["typo"][..],
        &["status", "--dry-run"],
        &["install", "--dry-run", "--dry-run"],
        &["uninstall", "typo"],
    ] {
        assert!(!fixture.run(arguments).status.success(), "{arguments:?}");
    }
    for (variable, path) in [
        ("SEEK_BIN", "relative/binary"),
        ("SEEK_BIN", "/does/not/exist"),
        ("SEEK_LOG", "relative/log"),
    ] {
        assert!(
            !bounded_output(fixture.command(&["install"]).env(variable, path))
                .status
                .success()
        );
    }
    assert_eq!(
        bounded_output(
            fixture
                .command(&["install"])
                .env("FIXTURE_BAD_VERSION", "1")
        )
        .status
        .code(),
        Some(42)
    );
    let template = asset("deploy/arbitrate-serve.plist");
    let template_path = fixture.root.path().join("deploy/arbitrate-serve.plist");
    fs::write(&template_path, template.replace("{{SEEK_BIN}}", "")).unwrap();
    assert!(!fixture.run(&["install"]).status.success());
    fs::write(template_path, template.replace("</array>", "</dict>")).unwrap();
    assert!(!fixture.run(&["install"]).status.success());
    assert_eq!(fs::read(&fixture.plist).unwrap(), valid_plist);
    assert!(!fixture.events().contains("unload"));
    fixture.assert_clean_stage();
}

#[test]
fn preserves_the_load_failure_exit_code_and_cleans_temporary_files() {
    let fixture = Fixture::new();
    let output = bounded_output(
        fixture
            .command(&["install"])
            .env("FIXTURE_LOAD_FAILURE", "1"),
    );
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    assert!(fixture.events().ends_with("load 600\n"));
    fixture.assert_clean_stage();
    let files: Vec<_> = fs::read_dir(fixture.plist.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files, [fixture.plist]);
}

#[test]
fn refuses_symlinks_without_changing_their_target() {
    let fixture = Fixture::new();
    let target = fixture.home.join("other");
    fs::write(&target, "untouched").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    fs::create_dir_all(fixture.log.parent().unwrap()).unwrap();
    symlink(&target, &fixture.log).unwrap();
    assert!(!fixture.run(&["install"]).status.success());
    assert_eq!(mode(&target), 0o644);
    assert_eq!(fs::read_to_string(&target).unwrap(), "untouched");
    assert!(fixture.log.is_symlink());
    assert!(!fixture.events().contains("load"));
    fixture.assert_clean_stage();
}

#[test]
fn verifies_job_state_even_when_launchctl_returns_success() {
    let fixture = Fixture::new();
    let output = bounded_output(fixture.command(&["install"]).env("FIXTURE_LOAD_NOOP", "1"));
    assert!(!output.status.success(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Loaded "));
    assert!(!fixture.run(&["status"]).status.success());
    success(fixture.run(&["install"]));
    let output = bounded_output(
        fixture
            .command(&["uninstall"])
            .env("FIXTURE_UNLOAD_NOOP", "1")
            .env("FIXTURE_REMOVE_NOOP", "1"),
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(fixture.plist.exists());
    success(fixture.run(&["status"]));
    success(bounded_output(
        fixture
            .command(&["uninstall"])
            .env("FIXTURE_UNLOAD_NOOP", "1"),
    ));
    assert!(!fixture.plist.exists());
    assert!(!fixture.run(&["status"]).status.success());
    fixture.assert_clean_stage();
}
