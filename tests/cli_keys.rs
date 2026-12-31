mod support;
use serde_json::Value;
use std::process::Output;
use support::TempRoot;

fn keys(root: &TempRoot, args: &[&str], code: i32) -> Output {
    let out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .current_dir(&root.path)
        .env("SEEK_HOME", root.path.join("home"))
        .arg("keys")
        .args(args)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(code), "{args:?}: {out:?}");
    if code == 0 {
        assert!(out.stderr.is_empty(), "{out:?}");
    } else {
        assert!(out.stdout.is_empty(), "{out:?}");
    }
    out
}

#[test]
fn usage_belongs_to_the_group_and_leaf_parsers() {
    let root = TempRoot::new("keys-usage");
    let help = keys(&root, &[], 2).stderr;
    assert!(String::from_utf8_lossy(&help).contains("arbitrate keys"));
    for arg in ["-h", "--help", "help"] {
        assert_eq!(keys(&root, &[arg], 0).stdout, help);
    }
    let unknown = keys(&root, &["no", "-h"], 2);
    let err = String::from_utf8(unknown.stderr).unwrap();
    assert_eq!(err.matches("unknown subcommand").count(), 1);
    assert!(err.as_bytes().ends_with(&help));
    for cmd in ["list", "actions"] {
        for flag in ["-h", "--help", "-no", "--json=yes"] {
            let err = String::from_utf8(keys(&root, &[cmd, flag], 2).stderr).unwrap();
            assert_eq!(
                err.matches(&format!("Usage of keys {cmd}:")).count(),
                1,
                "{err}"
            );
        }
        for stop in ["--", "trailing", "-json=false"] {
            let out = keys(&root, &[cmd, stop, "--json=false"], 0);
            assert!(out.stdout.starts_with(b"Action"));
        }
    }
    assert!(!root.path.join("home").exists());
}

#[test]
fn snapshot_and_actions_use_distinct_wire_formats_in_display_order() {
    let root = TempRoot::new("keys-list");
    let home = root.path.join("home");
    let defaults = keys(&root, &["list"], 0);
    let plain = String::from_utf8(defaults.stdout).unwrap();
    assert!(plain.contains("Action                Key             Source"));
    assert!(plain.contains("submit                enter           default"));
    std::fs::create_dir(&home).unwrap();
    std::fs::write(
        home.join("keybindings.toml"),
        "[bindings]\nclear-screen = \"ctrl+x\"\n",
    )
    .unwrap();
    let list = keys(&root, &["list", "--json=false", "-json"], 0);
    let rows: Vec<Value> = std::str::from_utf8(&list.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let actions: Vec<Value> =
        serde_json::from_slice(&keys(&root, &["actions", "--json"], 0).stdout).unwrap();
    let names = [
        "submit",
        "steer",
        "interrupt",
        "cancel",
        "cycle-mode",
        "clear-screen",
        "toggle-reasoning",
        "toggle-help",
        "history-prev",
        "history-next",
    ];
    assert_eq!((rows.len(), actions.len()), (10, 10));
    for (i, name) in names.iter().enumerate() {
        assert_eq!(rows[i]["Action"], *name);
        assert_eq!(actions[i]["Action"], *name);
        assert!(actions[i]["Description"].is_string());
        assert_eq!(rows[i]["Description"], actions[i]["Description"]);
        assert_eq!(rows[i]["Source"], if i == 5 { "user" } else { "default" });
    }
    assert_eq!(rows[5]["Key"], "ctrl+x");
    assert_eq!(actions[5]["Default"], "ctrl+l");
    let text = String::from_utf8(keys(&root, &["actions"], 0).stdout).unwrap();
    assert!(text.contains("Default") && text.contains("~/.arbitrate/keybindings.toml"));
}

#[test]
fn check_uses_only_first_path_and_list_discards_invalid_config_warnings() {
    let root = TempRoot::new("keys-check");
    let home = root.path.join("home");
    std::fs::create_dir(&home).unwrap();
    let legacy = root.path.join(".seek");
    std::fs::create_dir(&legacy).unwrap();
    std::fs::write(legacy.join("keybindings.toml"), "[bindings]\nbad=\"z\"").unwrap();
    assert!(keys(&root, &["check", "-h"], 0).stdout.starts_with(b"ok: "));
    std::fs::write(home.join("keybindings.toml"), "[bindings]\nbad=\"x\"").unwrap();
    for args in [&["check"][..], &["check", "-h", "ignored"], &["check", ""]] {
        let err = String::from_utf8(keys(&root, args, 2).stderr).unwrap();
        assert!(err.contains("unknown action") && !err.contains("Usage:"));
    }
    assert!(String::from_utf8_lossy(&keys(&root, &["list"], 0).stdout).contains("default"));
    std::fs::write(
        root.path.join("custom.toml"),
        "[bindings]\nclear-screen=\"ctrl+x\"",
    )
    .unwrap();
    assert_eq!(
        keys(&root, &["check", "custom.toml", "-h"], 0).stdout,
        b"ok: custom.toml\n"
    );
}
