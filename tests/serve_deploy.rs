#[cfg(target_os = "macos")]
#[path = "support/serve_process.rs"]
mod serve_process;
use std::{fs, path::Path};

const LABEL: &str = "com.bluetoblack9.arbitrate-serve";

fn asset(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn plist_value<'a>(xml: &'a str, key: &str) -> &'a str {
    xml.split_once(&format!("<key>{key}</key>"))
        .unwrap_or_else(|| panic!("missing plist key {key}"))
        .1
        .trim_start()
}

fn plist_arguments(xml: &str) -> Vec<&str> {
    let array = plist_value(xml, "ProgramArguments")
        .strip_prefix("<array>")
        .unwrap()
        .split_once("</array>")
        .unwrap()
        .0;
    array
        .split("<string>")
        .skip(1)
        .map(|item| item.split_once("</string>").unwrap().0)
        .collect()
}

#[test]
fn service_units_use_web_and_allow_graceful_shutdown() {
    for (path, executable, log) in [
        (
            "deploy/arbitrate-serve.plist",
            "{{SEEK_BIN}}",
            "{{SEEK_LOG}}",
        ),
        (
            "docs/serve/arbitrate-serve.plist",
            "/Users/EXAMPLE/.local/bin/arbitrate",
            "/Users/EXAMPLE/Library/Logs/arbitrate-serve.log",
        ),
    ] {
        let xml = asset(path);
        assert_eq!(
            plist_arguments(&xml),
            [executable, "serve", "--frontend=web"],
            "{path}"
        );
        for (key, value) in [
            ("Label", format!("<string>{LABEL}</string>")),
            ("Umask", "<integer>63</integer>".into()),
            ("RunAtLoad", "<true/>".into()),
            ("KeepAlive", "<true/>".into()),
            ("ExitTimeOut", "<integer>30</integer>".into()),
            ("ThrottleInterval", "<integer>10</integer>".into()),
            ("StandardOutPath", format!("<string>{log}</string>")),
            ("StandardErrorPath", format!("<string>{log}</string>")),
        ] {
            assert!(plist_value(&xml, key).starts_with(&value), "{path} {key}");
        }
    }

    let unit = asset("docs/serve/arbitrate-serve.service");
    let service = unit.split_once("[Service]").unwrap().1;
    let service = service.split_once("[Install]").unwrap().0;
    for (key, expected) in [
        ("ExecStart", "%h/.local/bin/arbitrate serve --frontend=web"),
        ("KillSignal", "SIGTERM"),
        ("KillMode", "mixed"),
        ("TimeoutStopSec", "30"),
        ("Restart", "on-failure"),
        ("RestartSec", "5"),
    ] {
        let values: Vec<_> = service
            .lines()
            .filter_map(|line| line.trim().split_once('='))
            .filter_map(|(name, value)| (name == key).then_some(value))
            .collect();
        assert_eq!(values, [expected], "{key}");
    }
}

#[cfg(target_os = "macos")]
#[path = "support/serve_deploy_macos.rs"]
mod macos;
