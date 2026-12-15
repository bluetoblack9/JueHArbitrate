mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use arbitrate_agent::hooksconfig::{AuditEntry, AuditLog, Event, Scope, TrustStore};
use arbitrate_core::paths::Paths;
use arbitrate_state::{
    memory::{Entry, ProjectMemory},
    session::{Session, Store},
};

use support::{TempRoot, snapshot_tree};

struct Cli {
    root: TempRoot,
    project: PathBuf,
    paths: Paths,
    sessions: PathBuf,
}

impl Cli {
    fn new() -> Self {
        let root = TempRoot::new("subcommands");
        let project = root.project_canonical("project");
        let paths = Paths::from_root(root.path.join("user"));
        let sessions = root.path.join("sessions");
        Self {
            root,
            project,
            paths,
            sessions,
        }
    }

    fn run(&self, args: &[&str], code: i32) -> (String, String) {
        let result = Command::new(env!("CARGO_BIN_EXE_arbitrate"))
            .current_dir(&self.project)
            .env("SEEK_HOME", self.root.path.join("user"))
            .env("SEEK_SESSIONS_DIR", &self.sessions)
            .args(args)
            .output()
            .unwrap();
        let stdout = String::from_utf8(result.stdout).unwrap();
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert_eq!(
            result.status.code(),
            Some(code),
            "{args:?}\n{stdout}\n{stderr}"
        );
        (stdout, stderr)
    }

    fn save(&self, timestamp: i64) -> (String, PathBuf) {
        let session = Session::new_at("model-test", ".", "", false, false, timestamp).unwrap();
        let id = session.id.clone();
        let store = Store::at(&self.sessions).unwrap();
        drop(store.create(session).unwrap());
        let path = self.sessions.join(format!("{id}.jsonl"));
        (id, path)
    }
}

#[test]
fn group_help_and_leaf_help_use_distinct_streams() {
    let cli = Cli::new();
    for (group, leaf) in [("session", "export"), ("memory", "list"), ("hooks", "list")] {
        for group_args in [
            vec![group],
            vec![group, "help"],
            vec![group, "-h"],
            vec![group, "--help"],
        ] {
            let (stdout, stderr) = cli.run(&group_args, 0);
            assert!(stdout.contains("Usage:") && stdout.contains(&format!("arbitrate {group}")));
            assert!(stderr.is_empty());
        }
        let (stdout, stderr) = cli.run(&[group, leaf, "-h"], 1);
        assert!(stdout.is_empty());
        assert!(stderr.contains(&format!("Usage of {group} {leaf}:")));
        assert!(stderr.ends_with("arbitrate: flag: help requested\n"));
        let (stdout, stderr) = cli.run(&[group, "unknown"], 1);
        if group == "session" {
            assert!(stdout.is_empty());
            assert!(stderr.contains("unknown session subcommand"));
        } else {
            assert!(stdout.contains("Usage:"));
            assert!(stderr.starts_with(&format!("{group}: unknown verb \"unknown\"")));
        }
    }
}

#[test]
fn export_selects_latest_or_explicit_id_and_accepts_options_in_both_positions() {
    let cli = Cli::new();
    let (stdout, stderr) = cli.run(&["session", "export"], 1);
    assert!(stdout.is_empty() && stderr.contains("no sessions in"));
    assert!(!cli.sessions.exists());

    let (first, source) = cli.save(1_600_000_000);
    let (latest, _) = cli.save(1_700_000_000);
    let source_bytes = std::fs::read(&source).unwrap();
    let source_time = std::fs::metadata(&source).unwrap().modified().unwrap();
    let (stdout, stderr) = cli.run(&["session", "export"], 0);
    assert!(stdout.contains(&latest) && !stdout.contains(&first));
    assert!(stderr.is_empty());

    for args in [
        ["session", "export", &first, "-o", "out/a.md"],
        ["session", "export", "--o", "out/b.md", &first],
    ] {
        let (stdout, stderr) = cli.run(&args, 0);
        assert!(stdout.is_empty());
        let prefix = format!("exported session {first} → ");
        assert!(stderr.starts_with(&prefix));
    }
    let markdown = std::fs::read_to_string(cli.project.join("out/a.md")).unwrap();
    assert!(markdown.contains(&first));
    assert_eq!(
        markdown,
        std::fs::read_to_string(cli.project.join("out/b.md")).unwrap()
    );
    assert_eq!(std::fs::read(&source).unwrap(), source_bytes);
    assert_eq!(
        std::fs::metadata(&source).unwrap().modified().unwrap(),
        source_time
    );

    for (args, expected) in [
        (
            &["session", "export", "a", "b"][..],
            "usage: arbitrate session export",
        ),
        (&["session", "export", "--o"], "flag needs an argument: -o"),
        (
            &["session", "export", &first, "-o"],
            "flag needs an argument: -o",
        ),
        (
            &["session", "export", "--nonsense"],
            "flag provided but not defined: -nonsense",
        ),
    ] {
        let (stdout, stderr) = cli.run(args, 1);
        assert!(stdout.is_empty() && stderr.contains(expected), "{stderr}");
    }
}

#[test]
fn export_rejects_source_paths_and_aliases() {
    let cli = Cli::new();
    let (id, source) = cli.save(1_700_000_000);
    let before = std::fs::read(&source).unwrap();
    let relative = Path::new("..")
        .join("sessions")
        .join(source.file_name().unwrap());
    let missing = cli.project.join("missing");
    let through_missing_parent = missing
        .join("..")
        .join("..")
        .join("sessions")
        .join(source.file_name().unwrap());
    let aliases = vec![source.clone(), relative, through_missing_parent];
    #[cfg(unix)]
    let aliases = {
        let symlink = cli.project.join("points-to-session.md");
        std::os::unix::fs::symlink(&source, &symlink).unwrap();
        let mut aliases = aliases;
        aliases.push(symlink);
        aliases
    };
    // A hard link to a managed source can be rejected by the read layer
    // itself. Exercise it last so the prior cases run with a valid source.
    let hardlink = cli.project.join("hardlink-to-session.md");
    for alias in aliases.into_iter().chain(std::iter::once_with(|| {
        std::fs::hard_link(&source, &hardlink).unwrap();
        hardlink
    })) {
        let (stdout, stderr) = cli.run(
            &["session", "export", &id, "-o", alias.to_str().unwrap()],
            1,
        );
        assert!(stdout.is_empty());
        assert!(stderr.contains("export:"));
        assert_eq!(std::fs::read(&source).unwrap(), before);
        assert!(!missing.exists());
    }
}

#[test]
fn memory_read_paths_are_noncreating_and_keep_ux_failures_at_exit_zero() {
    let cli = Cli::new();
    let cases = [
        (&["memory", "ls"][..], "no memory entries\n", ""),
        (
            &["memory", "list", "--archived"],
            "no archived entries\n",
            "",
        ),
        (
            &["memory", "show"],
            "",
            "usage: arbitrate memory show <name>\n",
        ),
        (
            &["memory", "get", "missing"],
            "",
            "memory: entry \"missing\" not found\n",
        ),
        (
            &["memory", "search"],
            "",
            "usage: arbitrate memory search <query>\n",
        ),
        (
            &["memory", "find", "two", "words"],
            "no entries matching \"two words\"\n",
            "",
        ),
        (
            &["memory", "archive", "missing", "-reason", "x"],
            "",
            "memory: entry \"missing\" not found\n",
        ),
    ];
    for (args, stdout, stderr) in cases {
        assert_eq!(cli.run(args, 0), (stdout.into(), stderr.into()));
    }
    for args in [
        &["memory", "archive", "-h"][..],
        &["memory", "archive", "-reason"],
        &["memory", "add", "-h"],
        &["memory", "add", "missing", "-tagline", "tagline"],
    ] {
        let (stdout, stderr) = cli.run(args, 0);
        assert!(
            stdout.is_empty() && stderr.contains("usage: arbitrate memory"),
            "{stderr}"
        );
    }
    assert!(!cli.root.path.join("user").exists());
    assert!(!cli.project.join(".arbitrate").exists());
}

#[test]
fn memory_persists_upserts_and_the_flags_first_archive_reason() {
    let cli = Cli::new();
    for (name, content, action) in [
        ("a", "first", "add"),
        ("a", "replaced", "remember"),
        ("b", "other", "add"),
    ] {
        let (stdout, stderr) = cli.run(
            &[
                "memory",
                action,
                name,
                "-tagline",
                "Two Words",
                "-content",
                content,
                "-tags",
                "one, two,,",
            ],
            0,
        );
        assert_eq!(stdout, format!("added {name:?} to project memory\n"));
        assert!(stderr.is_empty());
    }
    let project = ProjectMemory::load_read_only(&cli.paths, &cli.project)
        .unwrap()
        .unwrap();
    let a = project.get("a").unwrap();
    assert_eq!(project.entries().len(), 2);
    assert_eq!(a.content, "replaced");
    assert_eq!(a.tags, ["one", "two"]);
    let (stdout, stderr) = cli.run(&["memory", "show", "a"], 0);
    assert!(stdout.contains("Tags:      one, two\n"));
    assert!(stdout.ends_with("\nreplaced\n") && stderr.is_empty());
    let (stdout, stderr) = cli.run(&["memory", "search", "two", "words"], 0);
    assert_eq!(
        stdout
            .lines()
            .filter_map(|line| line.chars().next())
            .collect::<Vec<_>>(),
        ['a', ' ', 'b', ' ']
    );
    assert!(stderr.is_empty());
    let (stdout, stderr) = cli.run(&["memory", "forget", "-reason", "cleanup", "a"], 0);
    assert_eq!(stdout, "archived \"a\" (reason: cleanup)\n");
    assert!(stderr.is_empty());
    let (stdout, stderr) = cli.run(&["memory", "archive", "b", "-reason", "ignored"], 0);
    assert_eq!(stdout, "archived \"b\" (reason: manual archive)\n");
    assert!(stderr.is_empty());
    let archived = project.load_archived().unwrap();
    assert_eq!(
        archived
            .iter()
            .map(|entry| entry.archive_reason.as_deref())
            .collect::<Vec<_>>(),
        [Some("cleanup"), Some("manual archive")]
    );
}

#[test]
fn memory_list_can_include_stale_entries_and_reports_archive_corruption() {
    let cli = Cli::new();
    let project = ProjectMemory::load_or_create(&cli.paths, &cli.project, 1_600_000_000).unwrap();
    project
        .add(Entry::new("stale-entry", "tagline", "body"), 1_600_000_000)
        .unwrap();
    project.run_gc_with_half_life(1_602_000_000, 86400).unwrap();
    let (stdout, _) = cli.run(&["memory", "list"], 0);
    assert!(stdout.contains("no active memory entries"));
    let (stdout, _) = cli.run(&["memory", "list", "--all"], 0);
    assert!(stdout.contains("stale-entry") && stdout.contains("[stale]"));
    std::fs::write(project.memory_dir().join("archived.jsonl"), b"broken\n").unwrap();
    let (stdout, stderr) = cli.run(&["memory", "list", "--archived"], 1);
    assert!(stdout.is_empty() && stderr.contains("archived.jsonl"));
}

#[test]
fn hooks_check_is_read_only_and_empty_tool_skips_wildcards() {
    let cli = Cli::new();
    let user_hooks = cli.paths.user_hooks_toml();
    std::fs::create_dir_all(user_hooks.parent().unwrap()).unwrap();
    std::fs::write(
        user_hooks,
        "[[pre_tool]]\nname='wildcard'\ncommand='touch ran'\nmatch={tool='*'}\n",
    )
    .unwrap();
    let project_hooks = arbitrate_core::paths::project_hooks_toml(&cli.project);
    std::fs::create_dir_all(project_hooks.parent().unwrap()).unwrap();
    std::fs::write(
        project_hooks,
        "[[pre_tool]]\nname='untrusted'\ncommand='touch ran'\n",
    )
    .unwrap();
    let before = snapshot_tree(&cli.root.path);
    let (stdout, stderr) = cli.run(&["hooks", "check", "--event", "pre_tool"], 0);
    assert_eq!(stdout, "no hooks match event=pre_tool tool=\n");
    assert!(stderr.contains("no matching project approval"), "{stderr}");
    let (stdout, _) = cli.run(
        &["hooks", "check", "--event", "pre_tool", "--tool", "write"],
        0,
    );
    assert!(stdout.contains("wildcard") && !stdout.contains("untrusted"));
    let (stdout, _) = cli.run(&["hooks", "ls", "--by-name"], 0);
    assert!(
        stdout.contains("AVG_MS") && stdout.contains("wildcard") && !stdout.contains("untrusted")
    );
    assert_eq!(snapshot_tree(&cli.root.path), before);
}

#[test]
fn hooks_trust_reset_is_scoped_unless_all_is_requested() {
    let cli = Cli::new();
    let store = TrustStore::new(&cli.paths);
    let digest = "a".repeat(64);
    for scope in [Scope::Hooks, Scope::Mcp] {
        store.approve(scope, &cli.project, &digest, 1).unwrap();
    }
    let (stdout, stderr) = cli.run(&["hooks", "trust"], 0);
    assert!(stdout.contains("hooks") && stdout.contains("mcp"));
    assert!(stderr.is_empty());
    let (_, stderr) = cli.run(&["hooks", "trust", "--reset"], 1);
    assert!(stderr.contains("flag needs an argument: -reset"));
    assert_eq!(store.list().entries.len(), 2);
    let (stdout, _) = cli.run(&["hooks", "trust", "--reset="], 0);
    assert!(stdout.starts_with("trust cleared for "));
    assert!(
        !store
            .is_trusted(Scope::Hooks, &cli.project, &digest)
            .unwrap()
    );
    assert!(store.is_trusted(Scope::Mcp, &cli.project, &digest).unwrap());
    store
        .approve(Scope::Hooks, &cli.project, &digest, 1)
        .unwrap();
    let (stdout, _) = cli.run(&["hooks", "trust", "--reset", "all"], 0);
    assert_eq!(stdout, "trust store cleared\n");
    assert!(store.list().entries.is_empty());
}

#[test]
fn hooks_audit_distinguishes_empty_and_filters_before_limiting() {
    let cli = Cli::new();
    let (stdout, stderr) = cli.run(&["hooks", "audit", "--denied"], 0);
    assert_eq!(stdout, "no audit entries\n");
    assert!(stderr.is_empty() && !cli.paths.hooks_audit_log().exists());
    for (ts, hook, tool, denied) in [
        (1, "older", "write", true),
        (2, "newer", "write", true),
        (3, "irrelevant", "read", false),
    ] {
        AuditLog::with_clock(&cli.paths, move || ts)
            .append(AuditEntry {
                session_id: String::new(),
                event: Event::PreTool,
                hook: hook.into(),
                tool: tool.into(),
                exit_code: if denied { 1 } else { 0 },
                denied,
                duration_ms: 15,
                reason: "test reason".into(),
                injected_bytes: None,
            })
            .unwrap();
    }
    let (stdout, _) = cli.run(
        &[
            "hooks", "audit", "--tool", "write", "--denied", "--limit", "1",
        ],
        0,
    );
    assert!(
        stdout.contains("newer") && !stdout.contains("older") && !stdout.contains("irrelevant")
    );
    assert!(stdout.contains("DENIED · test reason"));
    let (stdout, _) = cli.run(&["hooks", "audit", "--since", "-1h", "--limit=-1"], 0);
    assert!(stdout.find("irrelevant").unwrap() < stdout.find("newer").unwrap());
    assert!(stdout.find("newer").unwrap() < stdout.find("older").unwrap());
    let (stdout, _) = cli.run(&["hooks", "audit", "--since", "1h"], 0);
    assert_eq!(stdout, "no matching audit entries\n");
    let (stdout, stderr) = cli.run(&["hooks", "audit", "--since", "1d"], 1);
    assert!(stdout.is_empty() && stderr.contains("invalid"));
    let (stdout, stderr) = cli.run(&["hooks", "audit", "--since=1d", "--since=1h"], 1);
    assert!(stdout.is_empty() && stderr.contains("invalid"));
}
