mod support;

#[test]
fn maintenance_flags_resolve_credentials_after_shortcuts() {
    let root = support::TempRoot::new("operations-contract");
    for flag in ["--dream=true", "-benchmark=self-hosting"] {
        let run = |args: &[&str]| {
            support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
                .env("SEEK_HOME", root.path.join("home"))
                .current_dir(&root.path)
                .arg(flag)
                .args(args)
                .output()
                .unwrap()
        };
        let out = run(&[]);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("no DeepSeek API key"),
            "{out:?}"
        );
        assert!(run(&["-version"]).status.success());
        assert!(run(&["-list"]).status.success());
        assert_eq!(run(&["-yolo", "-plan"]).status.code(), Some(1));
    }
}

#[test]
fn keys_dispatch_precedes_root_help_and_uses_usage_exit() {
    let root = support::TempRoot::new("keys-contract");
    for (args, code) in [
        (&["keys", "-h"][..], 0),
        (&["keys"], 2),
        (&["keys", "list", "--help"], 2),
        (&["keys", "actions", "-h"], 2),
        (&["keys", "check", "-h"], 0),
    ] {
        let out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
            .env("SEEK_HOME", root.path.join("missing"))
            .current_dir(&root.path)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        assert_eq!(out.stderr.is_empty(), code == 0);
        assert_eq!(out.stdout.is_empty(), code != 0);
    }
}

const EXPECTED_FLAGS: [&str; 32] = [
    "p",
    "model",
    "max-turns",
    "max-tokens",
    "auto-continue",
    "yolo",
    "plan",
    "json",
    "resume",
    "continue",
    "no-save",
    "no-suggest",
    "no-cron-tick",
    "list",
    "no-project-md",
    "provider",
    "base-url",
    "provider-name",
    "theme",
    "rpc",
    "benchmark",
    "benchmark-out",
    "version",
    "upgrade",
    "upgrade-force",
    "upgrade-dry-run",
    "upgrade-check",
    "install",
    "dream",
    "dream-write",
    "keep-checkpoints",
    "tools",
];

#[test]
fn contract_complete_and_consistent() {
    let v: serde_json::Value =
        serde_json::from_str(&support::load_fixture("cli-contract.json")).unwrap();
    let flags = v["flags"].as_array().unwrap();
    assert_eq!(flags.len(), 32);
    let names: Vec<&str> = flags.iter().map(|f| f["name"].as_str().unwrap()).collect();
    for e in EXPECTED_FLAGS {
        assert!(names.contains(&e), "缺 flag {e}");
    }
    for f in flags {
        for k in ["name", "type", "default", "owner"] {
            assert!(f.get(k).is_some(), "flag {} 缺 {k}", f["name"]);
        }
        assert!(["M2", "M3", "M4", "M5"].contains(&f["owner"].as_str().unwrap()));
    }
    let d = &v["dispatch"];
    assert_eq!(d["pre_parse_subcommands"].as_array().unwrap().len(), 12);
    assert_eq!(
        d["positional_lanes_after_parse"].as_array().unwrap().len(),
        3
    );
    let order: Vec<&str> = d["post_parse_short_circuit_order"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    assert_eq!(
        order,
        [
            "version",
            "upgrade|upgrade-dry-run|upgrade-force",
            "upgrade-check",
            "install"
        ]
    );
    assert_eq!(v["exit_codes"]["unknown_tools_name"], 2);
    assert_eq!(v["exit_codes"]["keys_usage_error"], 2);
    for field in [
        "help_verb_first_position_only",
        "help_flags_any_position_before_dashdash",
        "help_scan_stops_at_dashdash",
    ] {
        assert_eq!(d[field], true, "帮助扫描契约缺少或改变 {field}");
    }
    assert_eq!(
        d["help_scan_cases"],
        serde_json::json!([
            {"argv":["help"], "requested":true},
            {"argv":["-p", "help"], "requested":false},
            {"argv":["-p", "-h"], "requested":true},
            {"argv":["-p", "--help"], "requested":true},
            {"argv":["--", "help"], "requested":false},
            {"argv":["--", "-h"], "requested":false},
            {"argv":["--", "--help"], "requested":false},
            {"argv":["-h", "--"], "requested":true}
        ])
    );
}

#[test]
fn subcommand_inventory_covers_all_canonical_entries() {
    use std::collections::BTreeSet;
    const COMMANDS: &[&str] = &[
        "skill install",
        "skill uninstall",
        "skill update",
        "skill list",
        "skill status",
        "skill stats",
        "skill create",
        "skill drafts",
        "skill drafts show",
        "skill drafts approve",
        "skill drafts reject",
        "memory list",
        "memory show",
        "memory search",
        "memory archive",
        "memory add",
        "agents list",
        "agents check",
        "agents create",
        "agents remove",
        "session export",
        "checkpoint list",
        "checkpoint restore",
        "checkpoint prune",
        "undo",
        "redo",
        "hooks list",
        "hooks check",
        "hooks trust",
        "hooks audit",
        "worktree list",
        "worktree gc",
        "cron create",
        "cron list",
        "cron delete",
        "cron run",
        "cron tick",
        "cron config check",
        "keys list",
        "keys check",
        "keys actions",
        "serve",
        "acp",
        "goal",
        "autopilot",
    ];
    const GROUPS: &[&str] = &[
        "skill",
        "skill drafts",
        "memory",
        "agents",
        "session",
        "checkpoint",
        "hooks",
        "worktree",
        "cron",
        "cron config",
        "keys",
    ];
    let v: serde_json::Value =
        serde_json::from_str(&support::load_fixture("cli-subcommands.json")).unwrap();
    assert_eq!(
        v["source_commit"],
        "cb27b90d2979f5f840526100b28ade586d034df9"
    );
    let commands = v["commands"].as_array().unwrap();
    let names: BTreeSet<&str> = commands
        .iter()
        .map(|c| c["command"].as_str().unwrap())
        .collect();
    assert_eq!(commands.len(), names.len(), "规范入口不能重复");
    assert_eq!(names, COMMANDS.iter().copied().collect::<BTreeSet<_>>());
    for c in commands {
        assert!(["M2", "M3", "M4", "M5"].contains(&c["owner"].as_str().unwrap()));
        assert!(c["aliases"].is_array());
        assert!(!c["sources"].as_array().unwrap().is_empty());
        for key in ["positionals", "parsing", "help", "errors"] {
            assert!(c[key].is_object(), "{} 缺少结构化 {key}", c["command"]);
        }
        for flag in c["flags"].as_array().unwrap() {
            for key in [
                "name",
                "aliases",
                "type",
                "declared_default",
                "repeatable",
                "help",
            ] {
                assert!(flag.get(key).is_some(), "{} 的 flag 缺 {key}", c["command"]);
            }
        }
        assert!(!c["cases"].as_array().unwrap().is_empty());
    }
    let groups = v["groups"].as_array().unwrap();
    let group_names: BTreeSet<&str> = groups
        .iter()
        .map(|g| g["command"].as_str().unwrap())
        .collect();
    assert_eq!(groups.len(), group_names.len());
    assert_eq!(group_names, GROUPS.iter().copied().collect::<BTreeSet<_>>());
    for g in groups {
        for key in ["no_args", "help", "unknown_subcommand"] {
            assert!(g[key].is_object(), "{} 缺 {key}", g["command"]);
        }
    }
    let serve = commands.iter().find(|c| c["command"] == "serve").unwrap();
    for name in ["frontend", "listen"] {
        assert!(
            serve["flags"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["name"] == name)
        );
    }
    for field in [
        "help_verb_first_position_only",
        "help_flags_any_position_before_dashdash",
        "help_scan_stops_at_dashdash",
    ] {
        assert_eq!(serve["help"][field], true, "serve 帮助扫描缺 {field}");
    }
    let help_cases = serve["help"]["help_scan_cases"].as_array().unwrap();
    for expected in [
        serde_json::json!({"argv":["--frontend=web", "-h"], "requested":true}),
        serde_json::json!({"argv":["--", "-h"], "requested":false}),
    ] {
        assert!(
            help_cases.contains(&expected),
            "serve 缺帮助边界样例: {expected}"
        );
    }
    assert!(
        !std::fs::read_to_string("docs/cli-source-audit.md")
            .unwrap()
            .trim()
            .is_empty()
    );
}

#[test]
fn binary_help_obeys_fixture_scan_cases_and_streams() {
    let fixture: serde_json::Value =
        serde_json::from_str(&support::load_fixture("cli-contract.json")).unwrap();
    let temp = support::TempRoot::new("cli-help");
    for case in fixture["dispatch"]["help_scan_cases"].as_array().unwrap() {
        let args = case["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap());
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_arbitrate"))
            .env_clear()
            .env("SEEK_HOME", temp.path.join("home"))
            .current_dir(&temp.path)
            .args(args)
            .output()
            .unwrap();
        let stdout = String::from_utf8(result.stdout).unwrap();
        if case["requested"] == true {
            assert_eq!(result.status.code(), Some(0), "{case}");
            assert!(result.stderr.is_empty(), "{case}");
            assert!(stdout.contains("arbitrate 0.1.0"), "{case}");
            assert!(
                stdout
                    .contains("interactive by default, print mode with -p, -json, or piped stdin")
            );
            for flag in EXPECTED_FLAGS {
                assert!(
                    stdout
                        .lines()
                        .any(|line| line.split_whitespace().next() == Some(&format!("-{flag}"))),
                    "{case}: missing -{flag}"
                );
            }
        } else {
            assert!(!stdout.contains("Usage:"), "{case}");
            assert!(
                !String::from_utf8(result.stderr).unwrap().contains("Usage:"),
                "{case}"
            );
        }
    }
}

#[test]
fn parser_help_and_parse_error_have_distinct_stderr_contracts() {
    for (arg, code, diagnostic) in [
        ("-help", 0, None),
        ("--h", 0, None),
        (
            "-unknown",
            2,
            Some("flag provided but not defined: -unknown"),
        ),
        (
            "-max-turns=09",
            2,
            Some("invalid value \"09\" for flag -max-turns"),
        ),
        (
            "-rpc=yes",
            2,
            Some("invalid boolean value \"yes\" for -rpc"),
        ),
        ("-p", 2, Some("flag needs an argument: -p")),
        ("---theme", 2, Some("bad flag syntax: ---theme")),
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_arbitrate"))
            .arg(arg)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{arg}");
        assert!(output.stdout.is_empty(), "{arg}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("Usage:"), "{stderr}");
        if let Some(diagnostic) = diagnostic {
            assert!(stderr.starts_with(diagnostic), "{stderr}");
        } else {
            assert!(stderr.starts_with("arbitrate 0.1.0"), "{stderr}");
        }
    }
}

#[test]
fn parser_preserves_go_boolean_and_positional_semantics() {
    use arbitrate::cli::args::{FlagKind, FlagParser};
    let specs = [("enabled", FlagKind::Bool), ("name", FlagKind::String)];
    let parse = |args: &[&str]| {
        FlagParser::parse(
            &args.iter().map(ToString::to_string).collect::<Vec<_>>(),
            &specs,
        )
        .unwrap()
    };
    let parsed = parse(&[
        "--name",
        "first",
        "-name=last",
        "--enabled",
        "false",
        "--name=ignored",
    ]);
    assert_eq!(parsed.string("name"), Some("last"));
    assert_eq!(parsed.bool("enabled"), Some(true));
    assert_eq!(parsed.positional, ["false", "--name=ignored"]);
    let parsed = parse(&["--enabled=False", "--", "-name", "literal"]);
    assert_eq!(parsed.bool("enabled"), Some(false));
    assert!(parsed.explicit("enabled"));
    assert!(!parsed.explicit("name"));
    assert_eq!(parsed.positional, ["-name", "literal"]);
    let parsed = parse(&["-", "--enabled"]);
    assert_eq!(parsed.positional, ["-", "--enabled"]);
}

#[test]
fn parser_accepts_go_signed_base_zero_integers() {
    use arbitrate::cli::args::{FlagKind, FlagParser};
    for (input, expected) in [
        ("-1", Some(-1)),
        ("+10", Some(10)),
        ("010", Some(8)),
        ("0_10", Some(8)),
        ("-0o10", Some(-8)),
        ("0x_2a", Some(42)),
        ("0B1_010", Some(10)),
        ("-0x8000000000000000", Some(i64::MIN)),
        ("9223372036854775807", Some(i64::MAX)),
        ("_1", None),
        ("1__0", None),
        ("0x_", None),
        ("0b2", None),
        ("08", None),
        ("9223372036854775808", None),
        ("-9223372036854775809", None),
    ] {
        let result = FlagParser::parse(&["-n".into(), input.into()], &[("n", FlagKind::Int)]);
        match expected {
            Some(expected) => assert_eq!(result.unwrap().int("n"), Some(expected), "{input}"),
            None => assert!(result.is_err(), "{input}"),
        }
    }
}

#[test]
fn export_option_reordering_keeps_values_and_bare_dash_attached() {
    use arbitrate::cli::args::{FlagKind, FlagParser, flags_first};
    let args = ["id", "--o", "-literal", "--test", "-"].map(str::to_owned);
    let options = flags_first(&args, &["o"]);
    let parsed = FlagParser::parse(
        &options,
        &[("o", FlagKind::String), ("test", FlagKind::Bool)],
    )
    .unwrap();
    assert_eq!(parsed.string("o"), Some("-literal"));
    assert_eq!(parsed.bool("test"), Some(true));
    assert_eq!(parsed.positional, ["id", "-"]);
}

#[test]
fn declared_defaults_and_all_flag_names_match_contract_fixture() {
    use arbitrate::cli::args::Flags;
    fn fields(flags: &Flags) -> [serde_json::Value; 32] {
        let f = flags;
        [
            serde_json::json!(f.prompt),
            serde_json::json!(f.model),
            serde_json::json!(f.max_turns),
            serde_json::json!(f.max_tokens),
            serde_json::json!(f.auto_continue),
            serde_json::json!(f.yolo),
            serde_json::json!(f.plan),
            serde_json::json!(f.json),
            serde_json::json!(f.resume),
            serde_json::json!(f.cont),
            serde_json::json!(f.no_save),
            serde_json::json!(f.no_suggest),
            serde_json::json!(f.no_cron_tick),
            serde_json::json!(f.list),
            serde_json::json!(f.no_project_md),
            serde_json::json!(f.provider),
            serde_json::json!(f.base_url),
            serde_json::json!(f.provider_name),
            serde_json::json!(f.theme),
            serde_json::json!(f.rpc),
            serde_json::json!(f.benchmark),
            serde_json::json!(f.benchmark_out),
            serde_json::json!(f.version),
            serde_json::json!(f.upgrade),
            serde_json::json!(f.upgrade_force),
            serde_json::json!(f.upgrade_dry_run),
            serde_json::json!(f.upgrade_check),
            serde_json::json!(f.install),
            serde_json::json!(f.dream),
            serde_json::json!(f.dream_write),
            serde_json::json!(f.keep_checkpoints),
            serde_json::json!(f.tools),
        ]
    }

    let fixture: serde_json::Value =
        serde_json::from_str(&support::load_fixture("cli-contract.json")).unwrap();
    let defaults = Flags::parse(&[]).unwrap();
    let default_fields = fields(&defaults);
    for (index, spec) in fixture["flags"].as_array().unwrap().iter().enumerate() {
        let name = spec["name"].as_str().unwrap();
        assert_eq!(default_fields[index], spec["default"], "{name}");
        assert!(!defaults.explicit(name));
        let (raw, expected) = match spec["type"].as_str().unwrap() {
            "bool" => ("True", serde_json::json!(true)),
            "int" => ("0x2A", serde_json::json!(42)),
            "string" => ("test", serde_json::json!("test")),
            _ => panic!("unknown fixture type"),
        };
        let parsed = Flags::parse(&[format!("--{name}={raw}")]).unwrap();
        assert_eq!(fields(&parsed)[index], expected, "{name}");
        assert!(parsed.explicit(name));
    }
}

#[test]
fn binary_executes_m2_leaf_help_and_unconditional_fixture_examples() {
    let fixture: serde_json::Value =
        serde_json::from_str(&support::load_fixture("cli-subcommands.json")).unwrap();
    let check = |args: &[&str], expected: &serde_json::Value| {
        let root = support::TempRoot::new("leaf-contract");
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_arbitrate"))
            .current_dir(root.project("cwd"))
            .env_clear()
            .env("SEEK_HOME", root.path.join("home"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code().map(i64::from),
            expected["exit_code"].as_i64(),
            "{args:?}: {out:?}"
        );
        if expected["stream"] == "stderr" {
            assert!(
                out.stdout.is_empty() && !out.stderr.is_empty(),
                "{args:?}: {out:?}"
            );
        }
    };
    for entry in fixture["commands"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["owner"] == "M2")
    {
        let name = entry["command"].as_str().unwrap();
        let mut args: Vec<_> = name.split_whitespace().collect();
        if matches!(name, "skill create" | "memory add") {
            args.push("fixture");
        }
        args.push("-h");
        check(&args, &entry["help"]);
        for case in entry["cases"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|case| case["preconditions"] == "none")
        {
            let args = case["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap())
                .collect::<Vec<_>>();
            check(&args, case);
        }
    }
}
