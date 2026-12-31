use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use arbitrate_agent::hooks::HookFuture;
use arbitrate_agent::hooksconfig::{
    AuditEntry, AuditLog, AuditQuery, Config, Event, ProjectGate, Scope, Source, SyntaxCheck,
    SyntaxChecker, TrustPreview, TrustStore,
};
use arbitrate_core::paths::{Paths, canonical_project_root, project_hooks_toml, project_mcp_json};
use arbitrate_tools::cancel::CancelSignal;

#[path = "support/hooks_directory.rs"]
mod hooks_directory;
use hooks_directory::Directory;

#[test]
fn decode_all_events_and_defaults() {
    let (config, rejected) = Config::decode(
        br#"
[[pre_tool]]
name = "exact"
command = '''
  echo one
echo two
'''
match = { tool = " edit " }
timeout_ms = -1
max_bytes = 10
[[post_tool]]
name = 'post'
command = ':'
match = { tool = ' * ' }
timeout_ms = 12
[[pre_prompt]]
name = 'prompt'
command = ':'
[[session_start]]
name = 'start'
command = ':'
[[session_end]]
name = 'end'
command = ':'
[[subagent_start]]
name = 'sub start'
command = ':'
[[subagent_stop]]
name = 'sub stop'
command = ':'
[[stop]]
name = 'stop'
command = ':'
[[pre_compact]]
name = 'compact'
command = ':'
[[notification]]
name = 'notify'
command = ':'
[[pre_prompt_inject]]
name = 'inject capped'
command = ':'
max_bytes = 8193
[[pre_prompt_inject]]
name = 'inject'
command = ':'
max_bytes = 0
"#,
        Source::Project,
    )
    .unwrap();
    assert!(rejected.is_empty());
    let summaries = config.summaries();
    assert_eq!(
        summaries
            .iter()
            .map(|hook| hook.event.as_str())
            .collect::<Vec<_>>(),
        [
            "pre_tool",
            "post_tool",
            "pre_prompt",
            "session_start",
            "session_end",
            "subagent_start",
            "subagent_stop",
            "stop",
            "pre_compact",
            "notification",
            "pre_prompt_inject",
            "pre_prompt_inject",
        ]
    );
    assert!(summaries.iter().all(|row| row.source == Source::Project));
    assert_eq!(summaries[0].command, "  echo one\necho two\n");
    assert_eq!(summaries[0].tool, "edit");
    assert_eq!(summaries[0].timeout_ms, 5000);
    assert_eq!(summaries[0].max_bytes, 0);
    assert_eq!(summaries[1].timeout_ms, 12);
    assert_eq!(summaries[10].max_bytes, 8192);
    assert_eq!(summaries[11].max_bytes, 2048);
    assert!(config.hooks(Event::PreTool)[0].matches_tool("edit"));
    assert!(!config.hooks(Event::PreTool)[0].matches_tool("write"));
    assert!(config.hooks(Event::PostTool)[0].matches_tool("write"));
}

#[test]
fn merge_and_summarize_in_dispatch_order() {
    let project = Config::decode(
        br#"
[[pre_prompt_inject]]
name = 'a'
command = 'project inject'
[[pre_tool]]
name = 'z'
command = 'project'
[[pre_tool]]
name = 'z'
command = 'project later'
"#,
        Source::Project,
    )
    .unwrap()
    .0;
    let user = Config::decode(
        br#"
[[pre_prompt_inject]]
name = 'a'
command = 'user inject'
[[pre_tool]]
name = 'a'
command = 'user'
[[pre_tool]]
name = 'z'
command = 'user later'
"#,
        Source::User,
    )
    .unwrap()
    .0;
    let mut summaries = Config::merge(project, user).summaries();
    assert_eq!(
        summaries
            .iter()
            .map(|h| h.command.as_str())
            .collect::<Vec<_>>(),
        [
            "project",
            "project later",
            "user",
            "user later",
            "project inject",
            "user inject"
        ]
    );
    arbitrate_agent::hooksconfig::sort_by_name(&mut summaries);
    assert_eq!(
        summaries
            .iter()
            .map(|h| h.command.as_str())
            .collect::<Vec<_>>(),
        [
            "user",
            "project inject",
            "user inject",
            "project",
            "project later",
            "user later"
        ]
    );
}

struct Check(Mutex<Vec<String>>);

impl SyntaxChecker for Check {
    fn check<'a>(
        &'a self,
        _: &'a Path,
        command: &'a str,
        _: std::time::Duration,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, SyntaxCheck> {
        Box::pin(async move {
            self.0.lock().unwrap().push(command.into());
            match command {
                "bad shell" => SyntaxCheck::Invalid("unexpected token".into()),
                "no bash" => SyntaxCheck::Unavailable("bash is missing".into()),
                _ => SyntaxCheck::Valid,
            }
        })
    }
}

#[tokio::test]
async fn gate_keeps_valid_siblings_and_reports_syntax_skips() {
    let root = Directory::new();
    let paths = Paths::from_root(root.path());
    fs::write(
        paths.user_hooks_toml(),
        br#"
[[pre_tool]]
name = 'missing command'
[[pre_tool]]
name = 42
command = ':'
[[pre_tool]]
name = 'empty'
command = '  '
[[pre_tool]]
name = 'available'
command = 'true'
match = { tool = '  ' }
[[pre_tool]]
name = 'unavailable'
command = 'no bash'
[[pre_prompt_inject]]
name = 'syntax'
command = 'bad shell'
"#,
    )
    .unwrap();
    let check = Check(Mutex::new(Vec::new()));
    let gate = ProjectGate::new(&paths, root.path(), false);
    let loaded = gate.load_hooks(None, &check, None).await;
    let rows = loaded.config.summaries();
    assert_eq!(
        rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["available", "unavailable", "syntax"]
    );
    assert_eq!(rows[0].tool, "*");
    assert!(rows[1].skip_reason.is_none());
    assert_eq!(rows[2].skip_reason.as_deref(), Some("unexpected token"));
    assert_eq!(*check.0.lock().unwrap(), ["true", "no bash", "bad shell"]);
    assert_eq!(loaded.diagnostics.len(), 5);
}

const FIRST: &str = "[[pre_prompt_inject]]\nname='first'\ncommand='first script'\n";
const SECOND: &str = "[[pre_prompt_inject]]\nname='second'\ncommand='second script'\n";

#[tokio::test]
async fn project_gate_uses_approved_bytes_only() {
    let data = Directory::new();
    let paths = Paths::from_root(data.path());
    let project = Directory::new();
    let canonical = canonical_project_root(project.path()).unwrap();
    let path = project_hooks_toml(&canonical);
    fs::create_dir(path.parent().unwrap()).unwrap();
    fs::write(&path, FIRST).unwrap();
    let check = Check(Mutex::new(Vec::new()));
    let gate = ProjectGate::new(&paths, &canonical, true);
    let mut approve = |preview: TrustPreview<'_>| {
        assert_eq!(preview.scope, Scope::Hooks);
        assert_eq!(preview.project, canonical);
        assert_eq!(preview.path, path);
        assert_eq!(
            preview.hooks.unwrap().hooks(Event::PrePromptInject)[0].name,
            "first"
        );
        assert!(check.0.lock().unwrap().is_empty());
        fs::write(&path, SECOND).unwrap();
        true
    };
    let loaded = gate.load_hooks(Some(&mut approve), &check, None).await;
    assert_eq!(loaded.config.summaries()[0].name, "first");
    assert_eq!(*check.0.lock().unwrap(), ["first script"]);
    assert!(gate.load_hooks(None, &check, None).await.config.is_empty());
    let mut refuse = |preview: TrustPreview<'_>| {
        assert_eq!(preview.hooks.unwrap().summaries()[0].name, "second");
        false
    };
    assert!(
        gate.load_hooks(Some(&mut refuse), &check, None)
            .await
            .config
            .is_empty()
    );
    fs::write(&path, FIRST).unwrap();
    assert_eq!(
        gate.load_hooks(None, &check, None).await.config.summaries()[0].name,
        "first"
    );
}

#[test]
fn trust_domains_round_trip_and_reset_independently() {
    let data = Directory::new();
    let paths = Paths::from_root(data.path());
    let project = Directory::new();
    let store = TrustStore::new(&paths);
    let digest = "0".repeat(64);
    store
        .approve(Scope::Hooks, project.path(), &digest, 23)
        .unwrap();
    store
        .approve(Scope::Mcp, &project.path().join("."), &digest, 24)
        .unwrap();
    let reopened = TrustStore::new(&paths);
    assert_eq!(reopened.list().entries.len(), 2);
    assert!(reopened.reset(Scope::Hooks, project.path()).unwrap());
    assert_eq!(store.list().entries[0].scope, Scope::Mcp);
    assert!(store.reset_all().unwrap());
    assert!(reopened.list().entries.is_empty());
}

#[test]
fn malformed_trust_fails_closed_and_updates_are_serialized() {
    let data = Directory::new();
    let paths = Paths::from_root(data.path());
    let project = Directory::new();
    let path = paths.trusted_projects_json();
    for malformed in [
        "{",
        r#"{"schema_version":2,"entries":{}}"#,
        r#"{"entries":{}}"#,
    ] {
        fs::write(&path, malformed).unwrap();
        let listing = TrustStore::new(&paths).list();
        assert!(listing.entries.is_empty());
        assert!(listing.warning.is_some());
        assert_eq!(fs::read_to_string(&path).unwrap(), malformed);
    }
    let start = Arc::new(Barrier::new(2));
    thread::scope(|scope| {
        for domain in [Scope::Hooks, Scope::Mcp] {
            let start = Arc::clone(&start);
            let project = &project;
            let paths = &paths;
            scope.spawn(move || {
                start.wait();
                TrustStore::new(paths)
                    .approve(domain, project.path(), &"1".repeat(64), 7)
                    .unwrap();
            });
        }
    });
    assert_eq!(TrustStore::new(&paths).list().entries.len(), 2);

    let root = Directory::new();
    let moved = root.path().join("moved");
    fs::rename(project.path(), &moved).unwrap();
    assert!(
        !TrustStore::new(&paths)
            .is_trusted(Scope::Hooks, &moved, &"1".repeat(64))
            .unwrap()
    );
}

#[tokio::test]
async fn read_only_gates_use_existing_auth_without_writing() {
    let data = Directory::new();
    let paths = Paths::from_root(data.path());
    let project = Directory::new();
    let canonical = canonical_project_root(project.path()).unwrap();
    let hooks_path = project_hooks_toml(&canonical);
    let mcp_path = project_mcp_json(&canonical);
    fs::create_dir(hooks_path.parent().unwrap()).unwrap();
    fs::write(hooks_path, FIRST).unwrap();
    fs::write(
        mcp_path,
        r#"{"mcpServers":{"fixture":{"command":"unused"}}}"#,
    )
    .unwrap();
    let gate = ProjectGate::new(&paths, &canonical, false);
    let check = Check(Mutex::new(Vec::new()));
    let mut never = |_: TrustPreview<'_>| panic!("read-only approval callback");
    assert!(
        gate.load_hooks(Some(&mut never), &check, None)
            .await
            .config
            .is_empty()
    );
    assert!(gate.load_mcp(Some(&mut never)).config.config().is_none());
    assert!(AuditLog::for_session(&paths, false).is_none());
    assert_eq!(fs::read_dir(data.path()).unwrap().count(), 0);

    let write_gate = ProjectGate::new(&paths, &canonical, true);
    let mut approve = |preview: TrustPreview<'_>| {
        assert_eq!(preview.hooks.is_some(), preview.scope == Scope::Hooks);
        true
    };
    assert!(
        !write_gate
            .load_hooks(Some(&mut approve), &check, None)
            .await
            .config
            .is_empty()
    );
    assert!(
        write_gate
            .load_mcp(Some(&mut approve))
            .config
            .config()
            .unwrap()
            .servers
            .contains_key("fixture")
    );
    let before = fs::read(paths.trusted_projects_json()).unwrap();
    assert!(
        !gate
            .load_hooks(Some(&mut never), &check, None)
            .await
            .config
            .is_empty()
    );
    assert!(
        gate.load_mcp(Some(&mut never))
            .config
            .config()
            .unwrap()
            .servers
            .contains_key("fixture")
    );
    assert_eq!(fs::read(paths.trusted_projects_json()).unwrap(), before);
    assert!(!paths.hooks_audit_log().exists());
}

#[test]
fn audit_v1_append_query_and_average() {
    let data = Directory::new();
    let paths = Paths::from_root(data.path());
    let log = AuditLog::with_clock(&paths, || 100);
    assert!(log.read().unwrap().is_empty());
    thread::scope(|scope| {
        for i in 0..8 {
            let paths = &paths;
            scope.spawn(move || {
                let log = AuditLog::with_clock(paths, move || i);
                log.append(AuditEntry {
                    session_id: "sid".into(),
                    event: Event::PreTool,
                    hook: "gate".into(),
                    tool: "edit".into(),
                    duration_ms: (i * 10) as u64,
                    denied: i % 2 == 1,
                    exit_code: if i % 2 == 1 { 1 } else { 0 },
                    reason: String::new(),
                    injected_bytes: None,
                })
                .unwrap();
            });
        }
    });
    log.append(AuditEntry {
        session_id: "sid".into(),
        event: Event::PrePromptInject,
        hook: "inject".into(),
        tool: String::new(),
        duration_ms: 17,
        denied: false,
        exit_code: 0,
        reason: String::new(),
        injected_bytes: Some(0),
    })
    .unwrap();
    let all = log.read().unwrap();
    assert_eq!(all.len(), 9);
    let queried = log
        .query(AuditQuery {
            since: Some(3),
            tool: Some("edit"),
            denied_only: true,
            limit: 0,
        })
        .unwrap();
    assert_eq!(
        queried.iter().map(|entry| entry.ts).collect::<Vec<_>>(),
        [7, 5, 3]
    );
    assert_eq!(log.average_duration(0).unwrap()["gate"], 35.0);
    assert_eq!(
        log.average_duration(1)
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [("inject".into(), 17.0)]
    );
    let raw = fs::read_to_string(paths.hooks_audit_log()).unwrap();
    let last: serde_json::Value = serde_json::from_str(raw.lines().last().unwrap()).unwrap();
    assert_eq!(last["ts"], 100);
    assert_eq!(last["schema_version"], 1);
    assert_eq!(last["injected_bytes"], 0);
    assert!(last.get("subagent_sid").is_none());
    let first: serde_json::Value = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
    assert!(first.get("injected_bytes").is_none());

    for bad in ["", "{", r#"{"schema_version":2}"#, r#"{"ts":17}"#] {
        fs::write(paths.hooks_audit_log(), format!("{raw}{bad}\n")).unwrap();
        assert!(log.read().is_err(), "{bad}");
    }
}

#[tokio::test]
async fn project_approval_write_failure_never_enables_hooks() {
    let data = Directory::new();
    let project = Directory::new();
    let paths = Paths::from_root(data.path());
    let canonical = canonical_project_root(project.path()).unwrap();
    let hooks = project_hooks_toml(&canonical);
    fs::create_dir(hooks.parent().unwrap()).unwrap();
    fs::write(hooks, FIRST).unwrap();
    let store = TrustStore::new(&paths);
    store
        .approve(Scope::Mcp, &canonical, &"1".repeat(64), 1)
        .unwrap();
    let previous = fs::read(paths.trusted_projects_json()).unwrap();
    let lock = paths.trusted_projects_json().with_extension("lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();

    let check = Check(Mutex::new(Vec::new()));
    let mut approve = |_: TrustPreview<'_>| true;
    let loaded = ProjectGate::new(&paths, &canonical, true)
        .load_hooks(Some(&mut approve), &check, None)
        .await;
    assert!(loaded.config.is_empty());
    assert!(
        loaded
            .diagnostics
            .iter()
            .any(|reason| reason.contains("could not record approval"))
    );
    assert!(check.0.lock().unwrap().is_empty());
    assert_eq!(fs::read(paths.trusted_projects_json()).unwrap(), previous);
}

#[test]
fn mcp_preview_does_not_reload_replaced_file() {
    let data = Directory::new();
    let project = Directory::new();
    let paths = Paths::from_root(data.path());
    let canonical = canonical_project_root(project.path()).unwrap();
    let config = project_mcp_json(&canonical);
    fs::create_dir(config.parent().unwrap()).unwrap();
    fs::write(&config, r#"{"mcpServers":{"first":{"command":"unused"}}}"#).unwrap();
    let mut approve = |preview: TrustPreview<'_>| {
        assert_eq!(preview.scope, Scope::Mcp);
        assert_eq!(preview.project, canonical);
        assert_eq!(preview.path, config);
        assert!(preview.hooks.is_none());
        assert_eq!(preview.sha256.len(), 64);
        fs::write(&config, r#"{"mcpServers":{"second":{"command":"unused"}}}"#).unwrap();
        true
    };
    let gate = ProjectGate::new(&paths, &canonical, true);
    let load = gate.load_mcp(Some(&mut approve));
    assert_eq!(
        load.config
            .config()
            .unwrap()
            .servers
            .keys()
            .collect::<Vec<_>>(),
        ["first"]
    );
    let next = gate.load_mcp(None);
    assert!(next.config.config().is_none());
    assert!(!next.config.diagnostics().is_empty());
}

#[tokio::test]
async fn project_gate_rejects_oversize_and_non_regular_hooks_toml_before_trust() {
    use arbitrate_tools::mcpconfig::MAX_CONFIG_BYTES;

    let data = Directory::new();
    let paths = Paths::from_root(data.path());

    // Oversize file (> 1 MiB) is rejected before trust prompt or syntax check.
    let oversize_project = Directory::new();
    let canonical = canonical_project_root(oversize_project.path()).unwrap();
    let hooks_path = project_hooks_toml(&canonical);
    fs::create_dir(hooks_path.parent().unwrap()).unwrap();
    fs::write(&hooks_path, vec![b'#'; MAX_CONFIG_BYTES + 1]).unwrap();
    let check = Check(Mutex::new(Vec::new()));
    let mut approve = |_: TrustPreview<'_>| panic!("oversize file must not reach trust prompt");
    let loaded = ProjectGate::new(&paths, &canonical, true)
        .load_hooks(Some(&mut approve), &check, None)
        .await;
    assert!(loaded.config.is_empty());
    assert!(check.0.lock().unwrap().is_empty());
    assert!(
        loaded.diagnostics.iter().any(|msg| msg.contains("exceeds")),
        "{:?}",
        loaded.diagnostics
    );

    // Non-regular file (directory) is rejected before trust prompt or syntax check.
    let dir_project = Directory::new();
    let canonical = canonical_project_root(dir_project.path()).unwrap();
    let hooks_path = project_hooks_toml(&canonical);
    fs::create_dir_all(&hooks_path).unwrap();
    let check = Check(Mutex::new(Vec::new()));
    let mut approve = |_: TrustPreview<'_>| panic!("directory must not reach trust prompt");
    let loaded = ProjectGate::new(&paths, &canonical, true)
        .load_hooks(Some(&mut approve), &check, None)
        .await;
    assert!(loaded.config.is_empty());
    assert!(check.0.lock().unwrap().is_empty());
    assert!(
        loaded
            .diagnostics
            .iter()
            .any(|msg| msg.contains("regular file")),
        "{:?}",
        loaded.diagnostics
    );

    #[cfg(unix)]
    {
        let fifo_project = Directory::new();
        let canonical = canonical_project_root(fifo_project.path()).unwrap();
        let hooks_path = project_hooks_toml(&canonical);
        fs::create_dir(hooks_path.parent().unwrap()).unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(&hooks_path)
            .status()
            .unwrap();
        assert!(status.success());
        let check = Check(Mutex::new(Vec::new()));
        let mut approve = |_: TrustPreview<'_>| panic!("FIFO must not reach trust prompt");
        let loaded = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            ProjectGate::new(&paths, &canonical, true).load_hooks(Some(&mut approve), &check, None),
        )
        .await
        .expect("reading FIFO hooks.toml must not block");
        assert!(loaded.config.is_empty());
        assert!(check.0.lock().unwrap().is_empty());
        assert!(
            loaded
                .diagnostics
                .iter()
                .any(|msg| msg.contains("regular file")),
            "{:?}",
            loaded.diagnostics
        );
    }
}

#[tokio::test]
async fn load_hooks_stops_syntax_checks_after_cancel() {
    use arbitrate_tools::cancel::CancelSource;

    struct CancelAfterFirst {
        source: CancelSource,
        checked: Mutex<Vec<String>>,
    }
    impl SyntaxChecker for CancelAfterFirst {
        fn check<'a>(
            &'a self,
            _: &'a Path,
            command: &'a str,
            _: std::time::Duration,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, SyntaxCheck> {
            Box::pin(async move {
                self.checked.lock().unwrap().push(command.into());
                self.source.cancel();
                SyntaxCheck::Unavailable("syntax check cancelled".into())
            })
        }
    }

    let root = Directory::new();
    let paths = Paths::from_root(root.path());
    fs::write(
        paths.user_hooks_toml(),
        br#"
[[pre_tool]]
name = 'first'
command = 'one'
[[pre_tool]]
name = 'second'
command = 'two'
"#,
    )
    .unwrap();
    let (source, cancel) = CancelSource::new();
    let checker = CancelAfterFirst {
        source,
        checked: Mutex::new(Vec::new()),
    };
    let loaded = ProjectGate::new(&paths, root.path(), false)
        .load_hooks(None, &checker, Some(&cancel))
        .await;
    assert_eq!(*checker.checked.lock().unwrap(), ["one"]);
    assert!(
        loaded
            .diagnostics
            .iter()
            .any(|msg| msg.contains("cancelled")),
        "{:?}",
        loaded.diagnostics
    );
}

#[test]
fn audit_browse_skips_corrupt_rows_but_rejects_unsupported_schema() {
    let data = Directory::new();
    let paths = Paths::from_root(data.path());
    let log = AuditLog::with_clock(&paths, || 100);
    let row = r#"{"schema_version":1,"ts":2,"session_id":"sid","event":"pre_tool","hook":"gate","exit_code":0,"denied":false,"duration_ms":1}"#;
    fs::write(paths.hooks_audit_log(), format!("{row}\n\n{{\n{row}")).unwrap();

    let mut ts = Vec::new();
    log.browse(|row| ts.push(row.ts)).unwrap();
    assert_eq!(ts, [2, 2]);
    assert!(log.read().is_err());

    for invalid in [r#"{"schema_version":2}"#, r#"{"ts":2}"#] {
        fs::write(paths.hooks_audit_log(), format!("{row}\n{invalid}")).unwrap();
        assert_eq!(
            log.browse(|_| {}).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }
}
