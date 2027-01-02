#[path = "support/serve_process.rs"]
mod serve_process;
mod support;

use std::process::Command;
use support::TempRoot;

#[test]
fn version_and_short_circuit_priority() {
    for (args, code, stdout, stderr) in [
        (
            &["-version", "-upgrade", "-install", "-theme=invalid", "goal"][..],
            0,
            "arbitrate 0.1.0\n",
            "",
        ),
        (&["-version", "goal"], 0, "arbitrate 0.1.0\n", ""),
        (
            &["-version", "-yolo", "-plan"],
            1,
            "",
            "arbitrate: --yolo and --plan are mutually exclusive\n",
        ),
        (
            &["-upgrade-force", "-upgrade-check", "-install"],
            1,
            "",
            "arbitrate: -upgrade: upgrade channel is not configured\n",
        ),
        (
            &["-upgrade-dry-run"],
            1,
            "",
            "arbitrate: -upgrade: upgrade channel is not configured\n",
        ),
        (
            &["-upgrade-check", "-install"],
            1,
            "",
            "arbitrate: -upgrade-check: upgrade channel is not configured\n",
        ),
        (
            &["-theme=invalid", "-list"],
            1,
            "",
            "arbitrate: --theme must be auto, dark, or light (got \"invalid\")\n",
        ),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), stdout, "{args:?}");
        assert_eq!(String::from_utf8(out.stderr).unwrap(), stderr, "{args:?}");
    }
}

#[test]
fn pre_parse_verbs_own_help() {
    let help = serve_process::bounded_output(
        support::isolated_command(env!("CARGO_BIN_EXE_arbitrate")).args(["serve", "-h"]),
    );
    assert!(help.status.success() && help.stdout.starts_with(b"arbitrate serve"));
    let root = serve_process::bounded_output(
        support::isolated_command(env!("CARGO_BIN_EXE_arbitrate")).arg("--help"),
    );
    assert!(
        String::from_utf8(root.stdout)
            .unwrap()
            .lines()
            .any(|line| line.trim_start().starts_with("serve ") && !line.contains("planned"))
    );
    let help = serve_process::bounded_output(
        support::isolated_command(env!("CARGO_BIN_EXE_arbitrate")).args(["keys", "-h"]),
    );
    assert!(help.status.success());
    assert!(help.stdout.starts_with(b"arbitrate keys"));
}

#[test]
fn cron_is_available_in_root_help() {
    let output = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(
        help.lines()
            .any(|line| line == "  cron         schedule prompts")
    );
}

#[test]
fn acp_positional_verb_terminates_flag_parsing() {
    // Trailing flags after the `acp` positional verb (such as `-version`) are
    // ignored: `arbitrate acp -version` enters the real ACP lane (failing on
    // missing provider key under a clean env rather than printing version or stub).
    let root = TempRoot::new("cli-acp-trailing-version");
    let out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", root.path.join("home"))
        .current_dir(&root.path)
        .args(["acp", "-version"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("no DeepSeek API key"),
        "expected provider error from real ACP lane; stderr={stderr:?}"
    );
    assert!(
        !stderr.contains("not yet implemented"),
        "acp must no longer hit stub; stderr={stderr:?}"
    );
}

#[test]
fn help_precedes_positional_stub_and_modifiers_follow_normal_dispatch() {
    let help = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .args(["acp", "-h"])
        .output()
        .unwrap();
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8(help.stdout).unwrap().contains("Usage:"));
    assert!(help.stderr.is_empty());
    let root = TempRoot::new("cli-modifiers");
    let run = |flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_arbitrate"))
            .env_clear()
            .env("SEEK_HOME", root.path.join("home"))
            .current_dir(&root.path)
            .args(flags)
            .args(["-p", "sample"])
            .output()
            .unwrap()
    };
    let plain = run(&[]);
    for flag in ["-dream-write", "--benchmark-out=report.json"] {
        let modified = run(&[flag]);
        assert_eq!(modified.status, plain.status);
        assert_eq!(modified.stdout, plain.stdout);
        assert_eq!(modified.stderr, plain.stderr);
        assert!(!root.path.join("report.json").exists());
    }
}

#[test]
fn list_wins_over_flag_and_positional_stubs_and_does_not_create_its_directory() {
    let temp = TempRoot::new("cli-list-empty");
    let (key, dir) = temp.seek_sessions_dir_uncreated_env();
    for args in [
        &["-list", "-rpc"][..],
        &["-list", "acp"],
        &["-theme=DaRk", "-list"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
            .env(&key, &dir)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("no saved sessions in {dir}\n")
        );
        assert!(out.stderr.is_empty());
        assert!(!std::path::Path::new(&dir).exists());
    }
}

#[test]
fn list_renders_sorted_session_headers_without_mutating_the_store() {
    use arbitrate_state::session::{Session, Store};
    let temp = TempRoot::new("cli-list");
    let (key, dir) = temp.seek_sessions_dir_env();
    let store = Store::at(&dir).unwrap();
    let old = Session::new_at("previous", ".", "", false, false, 0).unwrap();
    let old_id = old.id.clone();
    drop(store.create(old).unwrap());
    let mut new = Session::new_at("123456789中xyz", ".", "", false, false, 1_709_251_199).unwrap();
    new.parent_id = old_id.clone();
    new.turns = 3;
    new.tool_calls = 6;
    let new_id = new.id.clone();
    drop(store.create(new).unwrap());
    std::fs::write(store.dir().join("bad.jsonl"), "broken\n").unwrap();
    let before = support::snapshot_tree(store.dir());
    let out = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .env(&key, &dir)
        .arg("-list")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[0].split_whitespace().collect::<Vec<_>>(),
        [
            "ID", "UPDATED", "(UTC)", "MODEL", "TURNS", "TOOLS", "PARENT"
        ]
    );
    assert_eq!(
        lines[1].split_whitespace().collect::<Vec<_>>(),
        [
            &new_id,
            "2024-02-29",
            "23:59:59",
            "123456789…",
            "3",
            "6",
            &old_id
        ]
    );
    assert_eq!(
        lines[2].split_whitespace().collect::<Vec<_>>(),
        [&old_id, "1970-01-01", "00:00:00", "previous", "0", "0", "-"]
    );
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .starts_with("warning: skipped unreadable session: bad:")
    );
    assert_eq!(support::snapshot_tree(store.dir()), before);
}

#[test]
fn top_level_help_lists_worktree_as_available() {
    let output = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        help.lines()
            .find(|line| line.trim_start().starts_with("worktree")),
        Some("  worktree     manage Git worktrees")
    );
}

#[test]
fn top_level_help_lists_agents_as_available() {
    let output = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    let agents_line = help
        .lines()
        .find(|line| line.trim_start().starts_with("agents"))
        .expect("agents line in --help");
    assert_eq!(agents_line, "  agents       manage typed-agent definitions");
    assert!(!agents_line.contains("(planned)"));
}

#[test]
fn top_level_help_lists_acp_as_available() {
    let output = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    let acp_line = help
        .lines()
        .find(|line| line.trim_start().starts_with("acp "))
        .expect("acp line in --help");
    assert_eq!(
        acp_line,
        "  acp          run the Agent Client Protocol over stdio"
    );
    assert!(!acp_line.contains("(planned)"));
}

#[test]
fn m5_lane_and_flag_dispatch_priority_matches_upstream() {
    let root = TempRoot::new("maintenance-lanes");
    for (args, dream) in [
        (&["-dream", "-rpc"][..], true),
        (&["-dream", "autopilot"][..], true),
        (&["-dream", "-benchmark=sample", "acp"][..], true),
        (&["-benchmark=sample", "-rpc"][..], false),
        (&["-benchmark=sample", "goal"][..], false),
        (&["-benchmark=sample", "acp"][..], false),
        (&["-benchmark=sample", "-p", "unused", "-json"][..], false),
    ] {
        let out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
            .current_dir(&root.path)
            .env("SEEK_HOME", root.path.join("home"))
            .env("DEEPSEEK_API_KEY", "fixture")
            .env("SEEK_ACP_PROVIDER", "invalid")
            .env("SEEK_ACP_LOG", root.path.join("trace"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(if dream { 0 } else { 1 }),
            "{args:?}: {out:?}"
        );
        assert!(out.stdout.is_empty(), "{args:?}: {out:?}");
        let expected = if dream {
            "no project memory"
        } else {
            "unknown benchmark task"
        };
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(expected),
            "{args:?}: {out:?}"
        );
        assert!(!root.path.join("trace").exists());
    }

    // Preceding top-level flag + `acp` enters the real ACP lane (not a stub).
    let acp_root = TempRoot::new("cli-provider-acp");
    let acp_out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .env("SEEK_HOME", acp_root.path.join("home"))
        .current_dir(&acp_root.path)
        .args(["-provider=deepseek", "acp"])
        .output()
        .unwrap();
    assert_eq!(acp_out.status.code(), Some(1));
    assert!(acp_out.stdout.is_empty());
    let acp_stderr = String::from_utf8(acp_out.stderr).unwrap();
    assert!(
        acp_stderr.contains("no DeepSeek API key"),
        "expected provider error from real ACP lane; stderr={acp_stderr:?}"
    );
    assert!(
        !acp_stderr.contains("not yet implemented"),
        "acp must no longer hit stub; stderr={acp_stderr:?}"
    );

    // Autopilot validates its arguments before benchmark task lookup.
    let root = TempRoot::new("cli-autopilot-over-benchmark");
    let out = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .env_clear()
        .env("SEEK_HOME", root.path.join("home"))
        .env("DEEPSEEK_API_KEY", "test-key")
        .current_dir(&root.path)
        .args(["-benchmark=sample", "autopilot"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains(r#"usage: arbitrate autopilot run "<goal>""#),
        "expected autopilot usage error; stderr={stderr:?}"
    );
}

#[test]
fn non_interactive_m5_entries_never_enter_tui_or_path_prompt() {
    for raw in [
        &["-provider=deepseek", "acp"][..],
        &["-rpc"][..],
        &["-dream"][..],
        &["-benchmark=sample"][..],
    ] {
        let args: Vec<String> = raw.iter().map(|s| (*s).to_owned()).collect();
        assert!(
            !arbitrate::cli::is_interactive_invocation(&args, true),
            "is_interactive_invocation must be false for {raw:?}"
        );
        let parsed = arbitrate::cli::args::Flags::parse(&args).unwrap();
        assert!(
            !arbitrate::cli::pathprompt::will_use_tui(&parsed, true),
            "will_use_tui must be false for {raw:?}"
        );
    }
}
