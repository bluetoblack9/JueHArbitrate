use arbitrate_tools::routines::notify::{dispatch_terminal_notifications, platform_notifier};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn asynchronous_webhook_panic_does_not_skip_speaker() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let os = calls.clone();
    let webhook = calls.clone();
    let speaker = calls.clone();
    dispatch_terminal_notifications(
        Some(Arc::new(move |_, _| {
            os.lock().unwrap().push("os");
            Ok(())
        })),
        true,
        Some(Arc::new(move |_, _, _| {
            let webhook = webhook.clone();
            Box::pin(async move {
                tokio::task::yield_now().await;
                webhook.lock().unwrap().push("webhook");
                panic!("asynchronous test panic");
            })
        })),
        Some(Arc::new(move |_, _, _| {
            speaker.lock().unwrap().push("speaker")
        })),
        "event".into(),
        "title".into(),
        "body".into(),
    )
    .await;
    assert_eq!(*calls.lock().unwrap(), ["os", "webhook", "speaker"]);
}

#[test]
fn platform_notifier_subprocess() {
    if std::env::var_os("ARBITRATE_TEST_NOTIFY_CHILD").is_some() {
        let title = format!("-{}", "字".repeat(100));
        let body = format!("\"quoted\"\n{}", "字".repeat(1500));
        let notify = platform_notifier();
        let result = notify(&title, &body);
        if std::env::var_os("ARBITRATE_TEST_NOTIFY_TIMEOUT").is_some() {
            assert!(result.unwrap_err().contains("timed out"));
        } else {
            result.unwrap();
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn platform_uses_literal_arguments_and_reaps_a_timed_out_command() {
    use arbitrate_state::atomic::random_bytes_8;
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};
    let path = std::env::temp_dir().join(format!(
        "arbitrate-notify-{:x}",
        u64::from_ne_bytes(random_bytes_8().unwrap())
    ));
    fs::create_dir(&path).unwrap();
    let command = path.join(if cfg!(target_os = "macos") {
        "osascript"
    } else {
        "notify-send"
    });
    let log = path.join("args");
    let pid = path.join("pid");
    let script = r#"#!/bin/sh
if [ -n "$ARBITRATE_TEST_NOTIFY_TIMEOUT" ]; then
    printf '%s' "$$" > "$ARBITRATE_TEST_NOTIFY_PID"
    exec /bin/sleep 30
fi
printf '%s\000' "$@" > "$ARBITRATE_TEST_NOTIFY_ARGS"
"#;
    fs::write(&command, script).unwrap();
    fs::set_permissions(&command, fs::Permissions::from_mode(0o700)).unwrap();
    // Verify the freshly created executable before measuring the notifier's
    // deadline. The OS may delay the first launch of a new executable.
    let check = Command::new(&command)
        .env_remove("ARBITRATE_TEST_NOTIFY_TIMEOUT")
        .env("ARBITRATE_TEST_NOTIFY_ARGS", &log)
        .arg("fixture")
        .output()
        .unwrap();
    assert!(check.status.success(), "{check:?}");
    assert_eq!(fs::read(&log).unwrap(), b"fixture\0");
    fs::remove_file(&log).unwrap();
    let make_child = || {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "platform_notifier_subprocess"])
            .env("PATH", &path)
            .env("DISPLAY", ":fixture")
            .env("ARBITRATE_TEST_NOTIFY_CHILD", "1")
            .env("ARBITRATE_TEST_NOTIFY_ARGS", &log)
            .env("ARBITRATE_TEST_NOTIFY_PID", &pid);
        child
    };
    let normal = make_child().output().unwrap();
    assert!(normal.status.success(), "{normal:?}");
    let data = fs::read(&log).unwrap();
    let args: Vec<_> = data
        .strip_suffix(b"\0")
        .unwrap()
        .split(|b| *b == 0)
        .map(|arg| std::str::from_utf8(arg).unwrap())
        .collect();
    if cfg!(target_os = "macos") {
        assert_eq!(args[0], "-e");
        assert!(args[1].contains("on run argv"));
        assert_eq!(args[2], "--");
    } else {
        assert_eq!(args[0], "--");
    }
    let [title, body] = &args[args.len() - 2..] else {
        panic!("missing literals")
    };
    assert!(title.starts_with("-字"));
    assert!(title.ends_with('…') && title.len() <= 256);
    assert!(body.starts_with("\"quoted\"\n"));
    assert!(body.ends_with('…') && body.len() <= 4096);

    let timed = make_child()
        .env("ARBITRATE_TEST_NOTIFY_TIMEOUT", "1")
        .output()
        .unwrap();
    assert!(timed.status.success(), "{timed:?}");
    #[cfg(target_os = "linux")]
    {
        fs::remove_file(&log).unwrap();
        assert!(
            make_child()
                .env_remove("DISPLAY")
                .env_remove("WAYLAND_DISPLAY")
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(!path.join("args").exists());
    }
    let pid_text = fs::read_to_string(pid).unwrap();
    assert!(
        !Command::new("/bin/kill")
            .args(["-0", &pid_text])
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::remove_dir_all(path).unwrap();
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[test]
fn desktop_notification_is_a_no_op_without_a_backend() {
    assert!(platform_notifier()("title", "body").is_ok());
}
