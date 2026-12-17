use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use arbitrate_tui::ports::{UpgradeOutcome, UpgradeRunOpts, UpgradeService};

use super::{CancelSource, mock_release};

const CHILD_TEST: &str = "upgrade::tests::native::native_upgrade_child";
const RUN_ID: &str = "ARBITRATE_TEST_NATIVE_UPGRADE_ID";
const HOST_PATH: &str = "ARBITRATE_TEST_NATIVE_UPGRADE_HOST";
const PARENT_PATH: &str = "ARBITRATE_TEST_NATIVE_UPGRADE_PARENT";
const MARKER: &str = "upgrade-session";

fn executable(dir: &Path, stem: &str) -> PathBuf {
    dir.join(format!("{stem}{}", env::consts::EXE_SUFFIX))
}

#[test]
fn native_upgrade_replaces_only_running_temporary_copy() {
    let root = tempfile::Builder::new()
        .prefix("arbitrate-native-upgrade-")
        .tempdir()
        .unwrap();
    let root = root.path().canonicalize().unwrap();
    let run_id = root.file_name().unwrap().to_str().unwrap();
    fs::write(root.join(MARKER), run_id).unwrap();

    let next = executable(&root, "next");
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let build = Command::new(rustc)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["--edition=2024", "tests/support/upgrade_next.rs", "-o"])
        .arg(&next)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );

    let parent = env::current_exe().unwrap().canonicalize().unwrap();
    let host = executable(&root, "old-host");
    fs::copy(&parent, &host).unwrap();
    let output = Command::new(&host)
        .args(["--ignored", "--exact", CHILD_TEST, "--nocapture"])
        .current_dir(&root)
        .env(RUN_ID, run_id)
        .env(HOST_PATH, &host)
        .env(PARENT_PATH, &parent)
        .output()
        .unwrap();
    let transcript = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{transcript}\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(transcript.contains(&format!("{run_id} old host 0.1.0")));
    assert!(transcript.contains(&format!("{run_id} upgraded 0.1.0 to v1.2.3")));
    assert_eq!(fs::read(&host).unwrap(), fs::read(&next).unwrap());

    #[cfg(windows)]
    {
        let backup = root.join("old-host.exe.old");
        assert!(fs::read(backup).unwrap() == fs::read(&parent).unwrap());
    }
    #[cfg(unix)]
    assert!(!root.join("old-host.old").exists());

    let version = Command::new(&host).arg("-version").output().unwrap();
    assert!(version.status.success());
    assert_eq!(version.stdout, b"arbitrate 1.2.3\n");
    assert!(version.stderr.is_empty());
}

#[tokio::test]
#[ignore = "started only by the native upgrade parent test"]
async fn native_upgrade_child() {
    let run_id = env::var(RUN_ID).expect("missing native upgrade session ID");
    let expected_host = PathBuf::from(env::var_os(HOST_PATH).expect("missing temporary host path"));
    let parent = PathBuf::from(env::var_os(PARENT_PATH).expect("missing parent executable path"));
    let cwd = env::current_dir().unwrap().canonicalize().unwrap();
    let current = env::current_exe().unwrap().canonicalize().unwrap();

    assert_eq!(
        cwd.parent(),
        Some(env::temp_dir().canonicalize().unwrap().as_path())
    );
    assert!(run_id.starts_with("arbitrate-native-upgrade-"));
    assert_eq!(
        cwd.file_name().and_then(|name| name.to_str()),
        Some(run_id.as_str())
    );
    assert_eq!(fs::read_to_string(cwd.join(MARKER)).unwrap(), run_id);
    assert_eq!(expected_host, executable(&cwd, "old-host"));
    assert_eq!(current, expected_host.canonicalize().unwrap());
    assert_eq!(current.parent(), Some(cwd.as_path()));
    assert_ne!(current, parent.canonicalize().unwrap());

    println!("{run_id} old host 0.1.0");
    let next = fs::read(executable(&cwd, "next")).unwrap();
    let (_server, upgrader) = mock_release(env::consts::OS, env::consts::ARCH, &next);
    let outcome = upgrader
        .run(UpgradeRunOpts::default(), CancelSource::new().1)
        .await
        .unwrap();
    assert_eq!(
        outcome,
        UpgradeOutcome::Upgraded {
            from: "0.1.0".into(),
            to: "v1.2.3".into()
        }
    );
    println!("{run_id} upgraded 0.1.0 to v1.2.3");
}
