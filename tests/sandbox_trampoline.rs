#![cfg(target_os = "linux")]

use arbitrate_tools::sandbox::{Options, TRAMPOLINE_ARG, capabilities, encode_options};
use std::{fs, path::Path, process::Command};

#[test]
fn product_trampoline_enforces_writes_and_fails_closed() {
    let root =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-landlock-{}", std::process::id()));
    let allowed = root.join("allowed");
    let temp = root.join("tmp");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&temp).unwrap();
    let target = allowed.join("output");
    let denied = root.join("denied");
    let options = |allow_network| {
        encode_options(&Options {
            writable_dirs: vec![allowed.to_str().unwrap().into()],
            allow_network,
        })
        .unwrap()
    };
    let probe = |encoded: &str, path: &Path| {
        Command::new(env!("CARGO_BIN_EXE_arbitrate"))
            .env("TMPDIR", &temp)
            .args([
                TRAMPOLINE_ARG,
                encoded,
                "--",
                "/bin/sh",
                "-c",
                r#"printf ok > "$1""#,
                "probe",
            ])
            .arg(path)
            .output()
            .unwrap()
            .status
            .code()
            .unwrap()
    };
    assert_eq!(probe("!", &target), 127);
    assert_eq!(probe(&options(false), &target), 127);
    assert!(!target.exists());
    if capabilities().fs_write {
        assert_eq!(probe(&options(true), &target), 0);
        assert_eq!(fs::read(&target).unwrap(), b"ok");
        assert_ne!(probe(&options(true), &denied), 0);
        assert!(!denied.exists());
    } else {
        assert_eq!(probe(&options(true), &target), 127);
        assert!(!target.exists());
    }
    fs::remove_dir_all(root).unwrap();
}
