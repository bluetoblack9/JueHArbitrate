mod support;

use std::path::Path;
use std::process::{Command, Output};
use support::TempRoot;

fn agents(project: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .env_clear()
        .env("SEEK_HOME", home)
        .current_dir(project)
        .arg("agents")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn agents_help_dispatches_without_provider_setup() {
    let root = TempRoot::new("agents-help");
    let project = root.project_canonical("project");
    let home = root.path.join("absent-home");
    let output = agents(&project, &home, &["--help"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Usage: arbitrate agents <verb> [args]"));
    assert!(output.stderr.is_empty());
    assert!(!home.exists());
    assert!(!project.join(".arbitrate").exists());
}

#[test]
fn leaf_errors_and_group_help_use_their_own_streams() {
    let root = TempRoot::new("agents-streams");
    let project = root.project_canonical("project");
    for (args, usage, message) in [
        (
            &["bad-verb"][..],
            "Usage: arbitrate agents <verb>",
            "unknown verb",
        ),
        (
            &["ls", "-h"],
            "Usage: arbitrate agents list",
            "flag: help requested",
        ),
        (
            &["list", "--", "-h"],
            "Usage: arbitrate agents list",
            "list: unexpected argument",
        ),
        (
            &["check", "extra", "-h"],
            "Usage: arbitrate agents check",
            "check: unexpected argument",
        ),
        (
            &["new", "-h"],
            "Usage: arbitrate agents create",
            "<name> must be the first argument",
        ),
        (
            &["create", "name", "--help"],
            "Usage: arbitrate agents create",
            "flag: help requested",
        ),
        (
            &["rm"],
            "Usage: arbitrate agents remove",
            "exactly one <name>",
        ),
    ] {
        let output = agents(&project, &root.path.join("home"), args);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(stderr.contains(usage), "{args:?}: {stderr}");
        assert!(
            stderr.lines().last().unwrap().starts_with("arbitrate: "),
            "{stderr}"
        );
        assert!(stderr.lines().last().unwrap().contains(message), "{stderr}");
    }
}

#[tokio::test]
async fn captured_entry_shares_help_and_flag_errors() {
    let (out, err, failure) = arbitrate::cli::subcommands::run_captured("agents", &[]).await;
    assert!(
        out.contains("Usage: arbitrate agents <verb> [args]"),
        "{out}"
    );
    assert!(err.is_empty(), "{err}");
    assert_eq!(failure, None);
    let args = ["check".into(), "--help".into()];
    let (out, err, failure) = arbitrate::cli::subcommands::run_captured("agents", &args).await;
    assert!(out.is_empty(), "{out}");
    assert_eq!(err, "Usage: arbitrate agents check\n");
    assert_eq!(failure.as_deref(), Some("flag: help requested"));
}

#[test]
fn check_fails_with_only_bad_definitions_but_list_still_loads_builtins() {
    let root = TempRoot::new("agents-bad-definitions");
    let project = root.project_canonical("project");
    let home = root.path.join("home");
    let project_agents = project.join(".arbitrate/agents");
    let user_agents = home.join("agents");
    std::fs::create_dir_all(&project_agents).unwrap();
    std::fs::create_dir_all(&user_agents).unwrap();
    std::fs::write(
        project_agents.join("bad-project.md"),
        "---\ndescription: x\ntools: read\n---\nRole.",
    )
    .unwrap();
    std::fs::write(user_agents.join("bad-user.md"), "missing frontmatter").unwrap();

    let result = agents(&project, &home, &["check"]);
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert_eq!(result.status.code(), Some(1), "{stdout}");
    assert!(stdout.starts_with("builtin: 3\nerror: "), "{stdout}");
    assert!(
        stdout.contains("bad-project.md") && stdout.contains("bad-user.md"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("no agent definition files found"),
        "{stdout}"
    );
    assert_eq!(
        result.stderr,
        b"arbitrate: check: 2 agent definition error(s)\n"
    );

    let result = agents(&project, &home, &["ls"]);
    assert!(result.status.success());
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(stdout.starts_with("3 agent type(s) defined"), "{stdout}");
    assert!(
        stdout.contains("TYPE") && stdout.contains("general-purpose"),
        "{stdout}"
    );
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert!(
        stderr.contains("bad-project.md") && stderr.contains("bad-user.md"),
        "{stderr}"
    );
}

#[test]
fn config_parse_failure_and_invalid_entries_have_distinct_check_results() {
    let root = TempRoot::new("agents-check-config");
    let project = root.project_canonical("project");
    let home = root.path.join("home");
    std::fs::create_dir(&home).unwrap();
    let config = home.join("config.json");
    for invalid in [
        "{",
        r#"{"schema_version":9,"agents":{"explore":{"model":"glm-5.3"}}}"#,
    ] {
        std::fs::write(&config, invalid).unwrap();
        let output = agents(&project, &home, &["check"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{stdout}"
        );
        assert_eq!(
            stdout,
            "builtin: 3\nno agent definition files found — only the three built-ins will load\n"
        );
    }
    std::fs::write(
        &config,
        r#"{"agents":{"explore":{"effort":"turbo"},"unknown":{"model":"glm-5.3"}}}"#,
    )
    .unwrap();
    let output = agents(&project, &home, &["check"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stdout.starts_with("builtin: 2, config agents: 1\nerror: "),
        "{stdout}"
    );
    assert!(
        stdout.contains("turbo") && stdout.contains("unknown"),
        "{stdout}"
    );
    assert_eq!(
        output.stderr,
        b"arbitrate: check: 2 agent definition error(s)\n"
    );
}

#[test]
fn aliases_manage_scopes_and_never_remove_project_definitions() {
    let root = TempRoot::new("agents-scopes");
    let project = root.project_canonical("project");
    let home = root.path.join("home");
    let out = agents(
        &project,
        &home,
        &[
            "new",
            "explore",
            "-description=custom role",
            "--tools",
            "read, , grep",
            "--effort",
            "high",
            "--max-turns",
            "-2",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let user_file = home.join("agents/explore.md");
    let text = std::fs::read_to_string(&user_file).unwrap();
    assert!(text.contains("tools: [read, grep]"));
    assert!(!text.contains("max_turns"));
    assert!(text.contains("TODO"));
    let out = agents(
        &project,
        &home,
        &[
            "create",
            "explore",
            "--description",
            "team role",
            "--project",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let project_file = project.join(".arbitrate/agents/explore.md");
    let original = std::fs::read(&project_file).unwrap();
    let listed = agents(&project, &home, &["list"]);
    let stdout = String::from_utf8(listed.stdout).unwrap();
    assert!(
        stdout.contains("team role") && stdout.contains("explore overrides:"),
        "{stdout}"
    );
    let out = agents(&project, &home, &["rm", "explore"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!user_file.exists());
    let out = agents(
        &project,
        &project.join(".arbitrate"),
        &["remove", "explore"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(std::fs::read(project_file).unwrap(), original);
}

#[test]
fn project_creation_remains_independent_of_an_unusable_user_path() {
    let root = TempRoot::new("agents-unusable-home");
    let project = root.project_canonical("project");
    let bad_home = root.path.join("home-is-a-file");
    std::fs::write(&bad_home, "fixture").unwrap();
    let args = ["create", "verify", "--description", "workspace role"];
    let out = agents(&project, &bad_home, &args);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("home-is-a-file"));
    let args = [
        "create",
        "verify",
        "--description",
        "workspace role",
        "--project",
    ];
    let out = agents(&project, &bad_home, &args);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = agents(&project, &bad_home, &["list"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("workspace role"));
    let out = agents(&project, &bad_home, &["remove", "verify"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("home-is-a-file"));
    assert_eq!(std::fs::read(&bad_home).unwrap(), b"fixture");
}

#[test]
fn list_truncates_multibyte_columns_and_flags_extra_create_positionals() {
    let root = TempRoot::new("agents-list-columns");
    let project = root.project_canonical("project");
    let home = root.path.join("home");
    let definitions = home.join("agents");
    std::fs::create_dir_all(&definitions).unwrap();
    let description = "日".repeat(23);
    std::fs::write(
        definitions.join("a-long-synthetic-name.md"),
        format!("---\ndescription: {description}\nprovider: 12345678901234567890日\n---\nRole.\n"),
    )
    .unwrap();
    let result = agents(&project, &home, &["list"]);
    assert!(result.status.success());
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(
        stdout.contains(&format!(
            "a-long-synthetic-… user     12345678901234567890…  {}…",
            "日".repeat(19)
        )),
        "{stdout}"
    );
    let out = agents(
        &project,
        &home,
        &[
            "create",
            "new-type",
            "-description",
            "d",
            "extra",
            "--project",
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("unexpected extra positional argument(s): [extra --project]")
    );
    assert!(!definitions.join("new-type.md").exists());
    assert!(!project.join(".arbitrate").exists());
}

#[cfg(unix)]
#[test]
fn cli_reports_out_of_scope_links_and_keeps_legacy_definitions_unloaded() {
    use std::os::unix::fs::symlink;

    let root = TempRoot::new("agents-legacy-boundaries");
    let project = root.project_canonical("project");
    let home = root.path.join("home");
    let project_agents = project.join(".arbitrate/agents");
    let legacy_agents = project.join(".seek/agents");
    std::fs::create_dir_all(&project_agents).unwrap();
    std::fs::create_dir_all(&legacy_agents).unwrap();
    let legacy = legacy_agents.join("legacy-only.md");
    let contents = b"---\ndescription: legacy-only role\n---\nRole.\n";
    std::fs::write(&legacy, contents).unwrap();
    symlink(&legacy, project_agents.join("linked.md")).unwrap();
    let output = agents(&project, &home, &["list"]);
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("legacy-only"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("escapes its scope"));
    let output = agents(&project, &home, &["check"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("legacy-only"));
    assert_eq!(std::fs::read(legacy).unwrap(), contents);
    assert!(!home.exists());
}

#[test]
fn help_variants_and_unknown_flags_behave_consistently() {
    let root = TempRoot::new("agents-help-and-flags");
    let project = root.project_canonical("project");
    let home = root.path.join("home");

    for args in [&[][..], &["help"], &["-h"], &["--help"]] {
        let out = agents(&project, &home, args);
        assert!(out.status.success(), "{args:?}");
        assert!(out.stderr.is_empty(), "{args:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(
            stdout.contains("Usage: arbitrate agents <verb> [args]"),
            "{args:?}: {stdout}"
        );
    }

    for args in [
        &["list", "--bogus"][..],
        &["check", "--bogus"],
        &["create", "verify", "--bogus"],
        &["remove", "--bogus"],
    ] {
        let out = agents(&project, &home, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stderr.contains("flag provided but not defined: -bogus"),
            "{args:?}: {stderr}"
        );
        assert!(
            stderr.contains("Usage: arbitrate agents "),
            "{args:?}: {stderr}"
        );
    }
}

#[test]
fn check_valid_and_mixed_definitions_report_counts_and_exit_codes() {
    let root = TempRoot::new("agents-check-valid-and-mixed");
    let project = root.project_canonical("project");
    let home = root.path.join("home");
    let project_agents = project.join(".arbitrate/agents");
    let user_agents = home.join("agents");
    std::fs::create_dir_all(&project_agents).unwrap();
    std::fs::create_dir_all(&user_agents).unwrap();
    std::fs::write(
        project_agents.join("verifier.md"),
        "---\ndescription: runs checks\n---\nVerify all changes.\n",
    )
    .unwrap();
    std::fs::write(
        user_agents.join("helper.md"),
        "---\ndescription: helper role\n---\nHelp out.\n",
    )
    .unwrap();

    let ok_out = agents(&project, &home, &["check"]);
    assert!(
        ok_out.status.success(),
        "{}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    assert!(ok_out.stderr.is_empty());
    let stdout = String::from_utf8(ok_out.stdout).unwrap();
    assert!(stdout.contains("project .arbitrate: 1"), "{stdout}");
    assert!(stdout.contains("user ~/.arbitrate: 1"), "{stdout}");
    assert!(stdout.contains("builtin: 3"), "{stdout}");
    assert!(
        stdout.ends_with("ok — all agent definitions valid\n"),
        "{stdout}"
    );

    // Replace valid user file with a broken one to exercise mixed valid/invalid check.
    std::fs::remove_file(user_agents.join("helper.md")).unwrap();
    std::fs::write(user_agents.join("broken.md"), "missing frontmatter").unwrap();
    let mixed = agents(&project, &home, &["check"]);
    assert_eq!(mixed.status.code(), Some(1));
    let mixed_out = String::from_utf8(mixed.stdout).unwrap();
    assert!(mixed_out.contains("project .arbitrate: 1"), "{mixed_out}");
    assert!(mixed_out.contains("builtin: 3"), "{mixed_out}");
    assert!(mixed_out.contains("error:"), "{mixed_out}");
    assert!(mixed_out.contains("broken.md"), "{mixed_out}");
    assert_eq!(
        mixed.stderr,
        b"arbitrate: check: 1 agent definition error(s)\n"
    );
}

#[test]
fn list_renders_all_lane_routing_formats() {
    let root = TempRoot::new("agents-list-lanes");
    let project = root.project_canonical("project");
    let home = root.path.join("home");
    let user_agents = home.join("agents");
    std::fs::create_dir_all(&user_agents).unwrap();

    std::fs::write(
        user_agents.join("only-model.md"),
        "---\ndescription: model only\nmodel: glm-5.3\n---\nRole.\n",
    )
    .unwrap();
    std::fs::write(
        user_agents.join("full-route.md"),
        "---\ndescription: provider and model\nprovider: glm\nmodel: glm-5.3\n---\nRole.\n",
    )
    .unwrap();
    std::fs::write(
        user_agents.join("with-effort.md"),
        "---\ndescription: effort lane\nprovider: glm\neffort: high\n---\nRole.\n",
    )
    .unwrap();
    std::fs::write(
        user_agents.join("with-turns.md"),
        "---\ndescription: turns lane\nmodel: glm-5.3\nmax_turns: 12\n---\nRole.\n",
    )
    .unwrap();

    let out = agents(&project, &home, &["list"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains(" inherit "), "{stdout}");
    assert!(stdout.contains(" glm-5.3 "), "{stdout}");
    assert!(stdout.contains(" glm/glm-5.3 "), "{stdout}");
    assert!(stdout.contains("effort=high"), "{stdout}");
    assert!(stdout.contains("max_turns=12"), "{stdout}");
}

#[test]
fn create_and_remove_verify_stdout_duplicates_builtin_and_missing_errors() {
    let root = TempRoot::new("agents-create-remove-messages");
    let project = root.project_canonical("project");
    let home = root.path.join("home");

    let created = agents(
        &project,
        &home,
        &["create", "reviewer", "--description", "reviews diffs"],
    );
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    assert!(created.stderr.is_empty());
    let created_stdout = String::from_utf8(created.stdout).unwrap();
    let expected_path =
        arbitrate_core::paths::canonical_project_root(&home.join("agents/reviewer.md")).unwrap();
    assert!(
        created_stdout.contains(&format!("created reviewer -> {}", expected_path.display())),
        "{created_stdout}"
    );
    assert!(
        created_stdout.contains("takes effect on the next arbitrate launch"),
        "{created_stdout}"
    );

    // Duplicate target fails without --force.
    let dup = agents(
        &project,
        &home,
        &["create", "reviewer", "--description", "duplicate"],
    );
    assert_eq!(dup.status.code(), Some(1));
    assert!(dup.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&dup.stderr)
            .contains("already exists (edit or delete it, there is no --force)")
    );

    // Removing builtin fails.
    let builtin_rm = agents(&project, &home, &["rm", "general-purpose"]);
    assert_eq!(builtin_rm.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&builtin_rm.stderr).contains("built-in"));

    // Removing missing user definition mentions Git for project definitions.
    let missing_rm = agents(&project, &home, &["rm", "nonexistent-role"]);
    assert_eq!(missing_rm.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing_rm.stderr)
            .contains("project-level agent types are checked in")
    );

    // Removing user definition reports removed <name> (<path>).
    let removed = agents(&project, &home, &["remove", "reviewer"]);
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    assert!(removed.stderr.is_empty());
    let removed_stdout = String::from_utf8(removed.stdout).unwrap();
    assert_eq!(
        removed_stdout,
        format!("removed reviewer ({})\n", expected_path.display())
    );
    assert!(!expected_path.exists());
}
