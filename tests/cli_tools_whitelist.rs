mod support;
use support::TempRoot;
#[test]
fn reserved_names_fail_before_any_session_or_request() {
    let tmp = TempRoot::new("tools");
    for name in ["agent", "schedule_wakeup", "bad_name"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_arbitrate"))
            .env_clear()
            .env("SEEK_HOME", tmp.user_root())
            .current_dir(tmp.project("p"))
            .args(matches!(name, "agent" | "schedule_wakeup").then_some("-no-save"))
            .args([
                "-provider",
                "compatible",
                "-base-url",
                "http://127.0.0.1:1/test",
                "-model",
                "local",
                "-tools",
                name,
                "-p",
                "hi",
                "-json",
            ])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let diagnostics = String::from_utf8_lossy(&output.stderr);
        assert!(
            diagnostics.starts_with(&format!(
                "-tools: unknown tool(s): {name}\navailable tools: "
            )),
            "{diagnostics}"
        );
        assert!(output.stdout.is_empty());
        assert!(!tmp.user_root().join("sessions").exists());
    }
}

#[test]
fn schedule_wakeup_is_available_in_a_saved_session_with_auto_tick_disabled() {
    let tmp = TempRoot::new("tools-wakeup-saved");
    let server = support::mock_http::MockHttp::start(vec![support::mock_http::Reply::Sse {
        chunks: vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into(),
        ],
        delay_ms: 0,
    }]);
    let output = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", tmp.user_root())
        .current_dir(tmp.project("p"))
        .args([
            "--no-cron-tick",
            "--no-suggest",
            "-provider",
            "compatible",
            "-base-url",
            &format!("http://{}/chat", server.addr),
            "-model",
            "local",
            "-tools",
            "schedule_wakeup",
            "-p",
            "hi",
            "-json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    let tools = payload["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["function"]["name"], "schedule_wakeup");
    assert!(!tmp.user_root().join("cron").exists());
}

#[test]
fn unavailable_cron_directory_omits_wakeup_without_a_write_probe() {
    let tmp = TempRoot::new("tools-wakeup-unavailable");
    let root = tmp.user_root();
    std::fs::create_dir_all(&root).unwrap();
    let cron = root.join("cron");
    std::fs::write(&cron, b"fixture non-directory").unwrap();
    assert_wakeup_unavailable(&tmp);
    assert_eq!(std::fs::read(cron).unwrap(), b"fixture non-directory");
}

#[cfg(unix)]
#[test]
fn readonly_cron_lock_omits_wakeup_without_changing_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempRoot::new("tools-wakeup-readonly-lock");
    let root = tmp.user_root();
    let cron = root.join("cron");
    std::fs::create_dir_all(&cron).unwrap();
    let lock = cron.join("jobs.jsonl.lock");
    std::fs::write(&lock, "").unwrap();
    std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o444)).unwrap();
    assert_wakeup_unavailable(&tmp);
    assert_eq!(
        std::fs::metadata(lock).unwrap().permissions().mode() & 0o777,
        0o444
    );
    assert!(!cron.join("jobs.jsonl").exists());
}

fn assert_wakeup_unavailable(tmp: &TempRoot) {
    let output = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", tmp.user_root())
        .current_dir(tmp.project("p"))
        .args([
            "--no-cron-tick",
            "-provider",
            "compatible",
            "-base-url",
            "http://127.0.0.1:1/test",
            "-model",
            "local",
            "-tools",
            "schedule_wakeup",
            "-p",
            "hi",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let diagnostics = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostics.contains("wakeup: cron store unavailable"),
        "{diagnostics}"
    );
    assert!(
        diagnostics.contains("unknown tool(s): schedule_wakeup"),
        "{diagnostics}"
    );
}

#[cfg(unix)]
#[test]
fn cron_permissions_omit_wakeup_when_owner_cannot_write_directory() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempRoot::new("tools-wakeup-unwritable-directory");
    let cron = tmp.user_root().join("cron");
    std::fs::create_dir_all(&cron).unwrap();
    // Group and other have write bits, but Unix applies the owner bits to us.
    std::fs::set_permissions(&cron, std::fs::Permissions::from_mode(0o577)).unwrap();
    let probe = cron.join("test-permissions");
    match std::fs::File::create_new(&probe) {
        Ok(file) => {
            // Privileged runners can bypass Unix permission bits.
            drop(file);
            std::fs::remove_file(probe).unwrap();
            return;
        }
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied),
    }

    assert_wakeup_unavailable(&tmp);
    assert!(!cron.join("jobs.jsonl.lock").exists());
    assert_eq!(
        std::fs::metadata(cron).unwrap().permissions().mode() & 0o777,
        0o577
    );
}

#[cfg(unix)]
#[test]
fn cron_permissions_omit_wakeup_when_existing_table_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempRoot::new("tools-wakeup-unreadable-table");
    let cron = tmp.user_root().join("cron");
    std::fs::create_dir_all(&cron).unwrap();
    let jobs = cron.join("jobs.jsonl");
    let row = r#"{"schema_version":1,"name":"fixture","schedule":"@every 1m","prompt":"fixture","last_status":"scheduled"}"#;
    std::fs::write(&jobs, row).unwrap();
    std::fs::set_permissions(&jobs, std::fs::Permissions::from_mode(0o200)).unwrap();
    match std::fs::File::open(&jobs) {
        Ok(_) => return, // Privileged runners can bypass Unix permission bits.
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied),
    }

    assert_wakeup_unavailable(&tmp);
    assert!(!cron.join("jobs.jsonl.lock").exists());
    assert_eq!(
        std::fs::metadata(&jobs).unwrap().permissions().mode() & 0o777,
        0o200
    );
    std::fs::set_permissions(&jobs, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(std::fs::read_to_string(jobs).unwrap(), row);
}
