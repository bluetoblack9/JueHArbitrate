mod support;

use arbitrate_tools::routines::flock::FileLock;
use std::time::{Duration, Instant};
use support::{
    TempRoot, isolated_command,
    mock_http::{MockHttp, Reply},
};

#[test]
fn print_and_json_share_startup_gate_and_release_the_global_lock() {
    for (args, enabled) in [
        (vec!["-p", "hello"], true),
        (vec!["-json", "-p", "hello"], true),
        (vec!["--no-cron-tick", "-p", "hello"], false),
        (vec!["--no-save", "-p", "hello"], false),
    ] {
        let root = TempRoot::new("cron-start");
        let home = root.path.join("home");
        let lock = home.join("cron/tick.lock");
        let seen = lock.clone();
        let model = MockHttp::start_with(move |_| {
            // Keep the foreground turn open until the startup scan has acquired its lock.
            let deadline = Instant::now() + Duration::from_secs(3);
            while enabled && !seen.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            Reply::Sse {chunks:vec!["data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into()],delay_ms:0}
        });
        let out = isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
            .current_dir(root.project("cwd"))
            .env("SEEK_HOME", &home)
            .env("SEEK_OPENCODE_CATALOG", "0")
            .args([
                "-provider",
                "compatible",
                "-base-url",
                &format!("http://{}/chat", model.addr),
                "-model",
                "local",
            ])
            .args(&args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?} {out:?}");
        assert_eq!(lock.exists(), enabled, "{args:?}");
        if enabled {
            assert!(FileLock::try_lock(&lock).unwrap().is_some());
        }
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(!stdout.contains("cron tick"));
        if args.contains(&"-json") {
            for line in stdout.lines() {
                serde_json::from_str::<serde_json::Value>(line).unwrap();
            }
        }
    }
}
