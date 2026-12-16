mod support;
use support::TempRoot;
#[test]
fn reserved_names_fail_before_any_session_or_request() {
    let tmp = TempRoot::new("tools");
    for name in [
        "agent",
        "schedule_wakeup",
        "enter_worktree",
        "exit_worktree",
        "bad_name",
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_arbitrate"))
            .env_clear()
            .env("SEEK_HOME", tmp.user_root())
            .current_dir(tmp.project("p"))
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
