mod support;

#[cfg(windows)]
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use arbitrate::cli::args::Flags;
use arbitrate::cli::upgrade::{Request, run_with_io};
use arbitrate::upgrade::{CheckCache, guard_run};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use arbitrate_tui::ports::{
    BoxFuture, CheckCacheEntry, ReleaseInfo, UpgradeError, UpgradeOutcome, UpgradeRunOpts,
    UpgradeService,
};
use support::{TempRoot, isolated_command, snapshot_tree};

const VERSION: &str = "0.1.0";
const THEME_ERROR: &str = "arbitrate: --theme must be auto, dark, or light (got \"invalid\")\n";

fn command(exe: impl AsRef<Path>, temp: &TempRoot) -> Command {
    let (home, home_dir) = temp.seek_home_uncreated_env();
    let (sessions, sessions_dir) = temp.seek_sessions_dir_uncreated_env();
    let mut cmd = isolated_command(exe.as_ref());
    cmd.current_dir(&temp.path)
        .env(home, home_dir)
        .env(sessions, sessions_dir);
    cmd
}

#[test]
fn upgrade_flags_short_circuit_without_writes() {
    let temp = TempRoot::new("cli-upgrade");
    let before = snapshot_tree(&temp.path);
    let exe = env!("CARGO_BIN_EXE_arbitrate");

    for name in [
        "upgrade",
        "upgrade-force",
        "upgrade-dry-run",
        "upgrade-check",
    ] {
        for prefix in ["-", "--"] {
            let flag = format!("{prefix}{name}");
            let output = command(exe, &temp)
                .args([flag.as_str(), "-theme=invalid", "-install"])
                .output()
                .unwrap();
            let label = if name == "upgrade-check" {
                "-upgrade-check"
            } else {
                "-upgrade"
            };
            assert_eq!(output.status.code(), Some(1), "{flag}");
            assert!(output.stdout.is_empty(), "{flag}");
            assert_eq!(
                output.stderr,
                format!("arbitrate: {label}: upgrade channel is not configured\n").as_bytes(),
                "{flag}",
            );

            let output = command(exe, &temp)
                .args([&format!("{flag}=false"), "-theme=invalid"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty());
            assert_eq!(output.stderr, THEME_ERROR.as_bytes());
        }
    }

    for (args, code, stdout, stderr) in [
        (
            &["-version", "-upgrade", "-install", "-theme=invalid"][..],
            0,
            "arbitrate 0.1.0\n",
            "",
        ),
        (
            &[
                "-upgrade-check",
                "-upgrade-dry-run",
                "-upgrade-force",
                "-install",
            ],
            1,
            "",
            "arbitrate: -upgrade: upgrade channel is not configured\n",
        ),
        (
            &["-upgrade-force", "-yolo", "-plan"],
            1,
            "",
            "arbitrate: --yolo and --plan are mutually exclusive\n",
        ),
        (
            &["-theme=invalid", "prompt", "--upgrade"],
            1,
            "",
            THEME_ERROR,
        ),
    ] {
        let output = command(exe, &temp).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        assert_eq!(output.stdout, stdout.as_bytes(), "{args:?}");
        assert_eq!(output.stderr, stderr.as_bytes(), "{args:?}");
    }

    let help = command(exe, &temp)
        .args(["-upgrade", "-h"])
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8(help.stdout).unwrap().contains("Usage:"));
    assert!(help.stderr.is_empty());
    let invalid = command(exe, &temp)
        .arg("-upgrade=invalid")
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    assert!(
        String::from_utf8(invalid.stderr)
            .unwrap()
            .contains("upgrade")
    );
    assert_eq!(snapshot_tree(&temp.path), before);
}

enum Response {
    Check(Result<Option<ReleaseInfo>, UpgradeError>),
    Run(UpgradeRunOpts, Result<UpgradeOutcome, UpgradeError>),
}

struct Stub {
    response: Response,
    cancelled: bool,
    calls: AtomicUsize,
}

impl UpgradeService for Stub {
    fn channel_configured(&self) -> bool {
        true
    }
    fn is_dev_build(&self) -> bool {
        false
    }

    fn check(
        &self,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<Option<ReleaseInfo>, UpgradeError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::Relaxed);
            assert_eq!(cancel.is_cancelled(), self.cancelled);
            let Response::Check(result) = &self.response else {
                panic!("check received a run request");
            };
            result.clone()
        })
    }

    fn run(
        &self,
        opts: UpgradeRunOpts,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<UpgradeOutcome, UpgradeError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::Relaxed);
            assert_eq!(cancel.is_cancelled(), self.cancelled);
            let Response::Run(expected, result) = &self.response else {
                panic!("run received a check request");
            };
            assert_eq!(opts.allow_dev, expected.allow_dev);
            assert_eq!(opts.dry_run, expected.dry_run);
            result.clone()
        })
    }

    fn load_check_cache(&self) -> Option<CheckCacheEntry> {
        panic!("explicit checks bypass cache")
    }
    fn save_check_cache(&self, _: &CheckCacheEntry) -> Result<(), String> {
        panic!("explicit checks bypass cache")
    }
}

fn release() -> ReleaseInfo {
    ReleaseInfo {
        tag: "v1.2.3".into(),
        version: "1.2.3".into(),
        notes: String::new(),
    }
}

#[tokio::test]
async fn parsed_requests_forward_options_and_route_outputs() {
    let default = UpgradeRunOpts::default();
    let both = UpgradeRunOpts {
        allow_dev: true,
        dry_run: true,
    };
    let force = UpgradeRunOpts {
        allow_dev: true,
        dry_run: false,
    };
    for (args, response, cancelled, code, stdout, stderr) in [
        (
            &["--upgrade-check"][..],
            Response::Check(Ok(None)),
            false,
            0,
            "arbitrate is up to date (0.1.0)\n",
            "",
        ),
        (
            &["-upgrade-check"],
            Response::Check(Ok(Some(release()))),
            false,
            0,
            "arbitrate update available: 0.1.0 → v1.2.3\nRun `arbitrate -upgrade` to install.\n",
            "",
        ),
        (
            &["-upgrade"],
            Response::Run(
                default.clone(),
                Ok(UpgradeOutcome::AlreadyLatest {
                    current: VERSION.into(),
                }),
            ),
            false,
            0,
            "",
            "",
        ),
        (
            &["--upgrade-check", "--upgrade-dry-run", "--upgrade-force"],
            Response::Run(
                both,
                Ok(UpgradeOutcome::DryRunVerified {
                    from: VERSION.into(),
                    to: "1.2.3".into(),
                }),
            ),
            false,
            0,
            "",
            "",
        ),
        (
            &["--upgrade-force"],
            Response::Run(
                force,
                Ok(UpgradeOutcome::Upgraded {
                    from: VERSION.into(),
                    to: "1.2.3".into(),
                }),
            ),
            false,
            0,
            "",
            "",
        ),
        (
            &["-upgrade-force=false", "-upgrade"],
            Response::Run(
                default,
                Err(UpgradeError::Verification("digest mismatch".into())),
            ),
            false,
            1,
            "",
            "arbitrate: -upgrade: upgrade verification error: digest mismatch\n",
        ),
        (
            &["-upgrade-check"],
            Response::Check(Err(UpgradeError::Cancelled)),
            true,
            1,
            "",
            "arbitrate: -upgrade-check: upgrade cancelled\n",
        ),
    ] {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let request = Request::from_flags(&Flags::parse(&args).unwrap()).unwrap();
        let service = Stub {
            response,
            cancelled,
            calls: AtomicUsize::new(0),
        };
        let (source, signal) = CancelSource::new();
        if cancelled {
            source.cancel();
        }
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            run_with_io(request, VERSION, &service, signal, &mut out, &mut err).await,
            code
        );
        assert_eq!(out, stdout.as_bytes());
        assert_eq!(err, stderr.as_bytes());
        assert_eq!(service.calls.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn force_only_bypasses_development_build_protection() {
    assert!(matches!(
        guard_run("demo", "app", VERSION, false, false),
        Err(UpgradeError::DevBuildBlocked(_))
    ));
    assert!(guard_run("demo", "app", VERSION, false, true).is_ok());
    assert!(guard_run("demo", "app", VERSION, true, false).is_ok());
    assert_eq!(
        guard_run("", "", VERSION, false, true),
        Err(UpgradeError::Unconfigured)
    );
    assert!(matches!(
        guard_run("WHYiyhw", "Seek", VERSION, false, true),
        Err(UpgradeError::ForbiddenChannel(_))
    ));
}

#[tokio::test]
async fn startup_cache_is_bound_to_channel_and_no_save_leaves_files_untouched() {
    let temp = TempRoot::new("upgrade-policy");
    let home = temp.path.join("user");
    let cache = CheckCache::new(Some(home.clone()), "demo", "app", false);
    let entry = CheckCacheEntry {
        schema_version: 1,
        channel_owner: "demo".into(),
        channel_repo: "app".into(),
        checked_at: 1,
        latest_tag: "v1.2.3".into(),
    };
    let cancel = CancelSource::new().1;
    for existing in [false, true] {
        if existing {
            cache.save(&entry).unwrap();
            assert_eq!(cache.load(), Some(entry.clone()));
            let changed = CheckCache::new(Some(home.clone()), "demo", "another", false);
            assert_eq!(changed.load(), None);
        }
        let before = snapshot_tree(&temp.path);
        let no_save = CheckCache::new(Some(home.clone()), "demo", "app", true);
        assert_eq!(
            no_save
                .probe_with(VERSION, true, cancel.clone(), || async {
                    panic!("disabled startup check attempted a request")
                })
                .await,
            None,
        );
        let mut probes = 0;
        assert_eq!(
            no_save
                .probe_with(VERSION, false, cancel.clone(), || async {
                    probes += 1;
                    Ok(Some(release()))
                })
                .await
                .as_deref(),
            Some("v1.2.3"),
        );
        assert_eq!(probes, 1);
        no_save.save(&entry).unwrap();
        assert_eq!(snapshot_tree(&temp.path), before);
    }
}

#[cfg(windows)]
#[test]
fn normal_startup_cleans_only_its_backup_after_short_circuits() {
    let temp = TempRoot::new("upgrade-startup");
    let copied = temp.path.join("renamed-arbitrate.exe");
    let backup = temp.path.join("renamed-arbitrate.exe.old");
    let other = temp.path.join("unrelated.exe.old");
    fs::copy(env!("CARGO_BIN_EXE_arbitrate"), &copied).unwrap();
    fs::write(&backup, b"original binary").unwrap();
    fs::write(&other, b"other backup").unwrap();

    for (flag, code, stdout, stderr) in [
        ("-version", 0, "arbitrate 0.1.0\n", ""),
        (
            "-upgrade",
            1,
            "",
            "arbitrate: -upgrade: upgrade channel is not configured\n",
        ),
    ] {
        let output = command(&copied, &temp)
            .args([flag, "-theme=invalid"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code));
        assert_eq!(output.stdout, stdout.as_bytes());
        assert_eq!(output.stderr, stderr.as_bytes());
        assert_eq!(fs::read(&backup).unwrap(), b"original binary");
        assert_eq!(fs::read(&other).unwrap(), b"other backup");
    }

    for _ in 0..2 {
        let output = command(&copied, &temp)
            .arg("-theme=invalid")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, THEME_ERROR.as_bytes());
        assert!(!backup.exists());
        assert_eq!(fs::read(&other).unwrap(), b"other backup");
    }
}
