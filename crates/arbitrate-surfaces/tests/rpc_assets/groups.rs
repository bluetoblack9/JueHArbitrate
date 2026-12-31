use std::fs;
use std::path::{Path, PathBuf};

use arbitrate_agent::hooksconfig::{AuditEntry, AuditLog, AuditRow, Event};
use arbitrate_core::paths::{project_hooks_toml, project_id};
use arbitrate_state::memory::{Entry, ProjectMemory};
use arbitrate_state::session::Session;
use arbitrate_surfaces::rpc::{Registry, RpcError};
use serde_json::{Value, json};

use super::{Fixture, call, snapshot};

async fn result(registry: &Registry, method: &str, params: Value) -> Value {
    let response = call(registry, method, params).await;
    assert!(response.error.is_none(), "{method}: {:?}", response.error);
    serde_json::from_str(response.result.unwrap().get()).unwrap()
}

async fn error(registry: &Registry, method: &str, params: Value, code: i32) -> RpcError {
    let response = call(registry, method, params).await;
    let error = response
        .error
        .unwrap_or_else(|| panic!("{method}: expected error {code}"));
    assert_eq!(error.code, code, "{method}: {error}");
    error
}

fn project(fixture: &Fixture, name: &str, now: i64) -> (PathBuf, ProjectMemory) {
    let cwd = fixture.root.join(name);
    fs::create_dir_all(&cwd).unwrap();
    let memory = ProjectMemory::load_or_create(&fixture.paths, &cwd, now).unwrap();
    (cwd, memory)
}

fn session(fixture: &Fixture, cwd: &Path, parent: &str) -> String {
    let mut session =
        Session::new_at("model", cwd.to_str().unwrap(), "", false, false, 100).unwrap();
    session.parent_id = parent.to_owned();
    let sid = session.id.clone();
    fixture.store.create(session).unwrap();
    sid
}

#[tokio::test]
async fn memory_browse_projects_and_entries_in_wire_order() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    assert_eq!(
        result(&registry, "memory/projects", Value::Null).await,
        json!({"projects":[]})
    );
    let missing = error(&registry, "memory/list", Value::Null, -32003).await;
    assert_eq!(missing.data, Some(json!({"project_id":""})));

    let (alpha_root, alpha) = project(&fixture, "alpha", 1);
    let (beta_root, beta) = project(&fixture, "beta", 4);
    let active = Entry {
        pinned: true,
        auto_sourced: true,
        stale_since: Some(3),
        ..Entry::new("z-last", "Summary", "Body")
    };
    alpha.add(active, 2).unwrap();
    alpha
        .add(Entry::new("a-first", "Other", "Body"), 2)
        .unwrap();
    alpha.add(Entry::new("archived", "", "Hidden"), 2).unwrap();
    alpha.archive("archived", None, 3).unwrap();
    let bad = fixture.paths.projects().join("ffffffffffffffff/memory");
    fs::create_dir_all(&bad).unwrap();
    fs::write(bad.join("manifest.json"), b"{\"schema_version\":2}").unwrap();

    let files = [
        "manifest.json",
        "memory.jsonl",
        "archived.jsonl",
        ".write.lock",
    ];
    let before = files.map(|name| fs::read(alpha.memory_dir().join(name)).unwrap());
    assert_eq!(
        result(
            &registry,
            "memory/projects",
            json!({"project_id":"../IGNORED"})
        )
        .await,
        json!({"projects":[
            {"project_id":beta.id(),"root":beta_root,"last_active_at":"1970-01-01T00:00:04Z","memories":0},
            {"project_id":alpha.id(),"root":alpha_root,"last_active_at":"1970-01-01T00:00:01Z","memories":2}
        ]})
    );
    assert_eq!(
        result(&registry, "memory/list", Value::Null).await,
        json!({"memories":[]})
    );
    assert_eq!(
        result(&registry, "memory/list", json!({"project_id":alpha.id()})).await,
        json!({"memories":[
            {"name":"a-first","tagline":"Other","updated_at":"1970-01-01T00:00:02Z"},
            {"name":"z-last","tagline":"Summary","updated_at":"1970-01-01T00:00:02Z","pinned":true,"stale":true}
        ]})
    );
    assert_eq!(
        result(
            &registry,
            "memory/get",
            json!({"project_id":alpha.id(),"name":"z-last"})
        )
        .await,
        json!({"name":"z-last","tagline":"Summary","content":"Body","tags":[],
            "created_at":"1970-01-01T00:00:02Z","updated_at":"1970-01-01T00:00:02Z",
            "last_recalled_at":"1970-01-01T00:00:02Z","recall_count":0,
            "pinned":true,"stale":true,"auto_sourced":true})
    );
    let missing = error(
        &registry,
        "memory/get",
        json!({"project_id":alpha.id(),"name":"Z-last"}),
        -32002,
    )
    .await;
    assert_eq!(
        missing.data,
        Some(json!({"project_id":alpha.id(),"name":"Z-last"}))
    );
    assert_eq!(
        before,
        files.map(|name| fs::read(alpha.memory_dir().join(name)).unwrap())
    );
    assert!(!bad.join(".write.lock").exists());

    ProjectMemory::load_or_create(&fixture.paths, &alpha_root, 4).unwrap();
    let first_id = alpha.id().min(beta.id());
    let missing = error(&registry, "memory/get", json!({"name":"absent"}), -32002).await;
    assert_eq!(
        missing.data,
        Some(json!({"project_id":first_id,"name":"absent"}))
    );
}

#[tokio::test]
async fn project_counts_main_sessions_by_path_and_reports_existing_project_files() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    let (cwd, alpha) = project(&fixture, "alpha", 1);
    let (beta_root, beta) = project(&fixture, "beta", 2);
    let sid = session(&fixture, &cwd, "");
    session(&fixture, &cwd, &sid);
    session(&fixture, Path::new(""), "");
    let moved = fixture.root.join("moved");
    fs::rename(&beta_root, &moved).unwrap();
    let beta_moved = ProjectMemory::load_or_create(&fixture.paths, &moved, 3).unwrap();
    assert_eq!(beta.id(), beta_moved.id());
    session(&fixture, &moved, "");
    let agents = cwd.join("AGENTS.md");
    let hooks = project_hooks_toml(&cwd);
    fs::write(&agents, "").unwrap();
    fs::write(&hooks, "").unwrap();
    fs::write(fixture.root.join("AGENTS.md"), "").unwrap();

    let mut expected = vec![
        json!({"project_id":alpha.id(),"root":cwd,"last_active_at":"1970-01-01T00:00:01Z","sessions":1,"memories":0}),
        json!({"project_id":beta.id(),"root":moved,"last_active_at":"1970-01-01T00:00:03Z","sessions":0,"memories":0}),
    ];
    expected.sort_by(|a, b| a["project_id"].as_str().cmp(&b["project_id"].as_str()));
    assert_eq!(
        result(
            &registry,
            "project/list",
            json!({"project_id":123,"name":false})
        )
        .await,
        json!({"projects":expected})
    );
    assert_eq!(
        result(&registry, "project/get", json!({"project_id":alpha.id()})).await,
        json!({"project_id":alpha.id(),"root":cwd,"first_seen":"1970-01-01T00:00:01Z",
            "last_seen":"1970-01-01T00:00:01Z","sessions":1,"memories":0,
            "agents_md_path":agents,"hooks_toml_path":hooks})
    );
    assert_eq!(
        result(&registry, "project/get", json!({"project_id":beta.id()})).await,
        json!({"project_id":beta.id(),"root":moved,"first_seen":"1970-01-01T00:00:02Z",
            "last_seen":"1970-01-01T00:00:03Z","sessions":0,"memories":0})
    );
    fs::remove_dir_all(&cwd).unwrap();
    let deleted = result(&registry, "project/get", json!({"project_id":alpha.id()})).await;
    assert_eq!(deleted["root"], json!(cwd));
    assert_eq!(deleted["sessions"], 1);
    assert!(deleted.get("agents_md_path").is_none());
    assert!(deleted.get("hooks_toml_path").is_none());
}

#[tokio::test]
async fn project_params_reject_invalid_shapes_before_reading() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    fs::create_dir_all(fixture.paths.root()).unwrap();
    fs::write(fixture.paths.projects(), b"blocked").unwrap();
    for (method, params) in [
        ("memory/projects", json!({"project_id":42})),
        ("memory/list", json!({"project_id":"AAAAAAAAAAAAAAAA"})),
        ("memory/list", json!({"project_id":"../root"})),
        ("memory/get", json!({"name":null})),
        ("project/list", json!([])),
        ("project/get", json!({"project_id":null})),
        ("hooks/list", json!({"project_id":"/bad"})),
    ] {
        error(&registry, method, params, -32602).await;
    }
    error(&registry, "memory/projects", json!({}), -32603).await;
    fs::remove_file(fixture.paths.projects()).unwrap();
    let id = "0123456789abcdef";
    for method in ["memory/list", "project/get", "hooks/list"] {
        let missing = error(&registry, method, json!({"project_id":id}), -32003).await;
        assert_eq!(missing.data, Some(json!({"project_id":id})));
    }
    let (_, alpha) = project(&fixture, "alpha", i64::MAX);
    assert!(!alpha.id().is_empty());
    error(&registry, "memory/projects", json!({}), -32603).await;
}

#[tokio::test]
async fn hooks_list_merges_duplicate_names_in_dispatch_order_without_shell_checks() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    assert_eq!(
        result(&registry, "hooks/list", Value::Null).await,
        json!({"hooks":[]})
    );
    fs::create_dir_all(fixture.paths.root()).unwrap();
    fs::write(
        fixture.paths.user_hooks_toml(),
        r#"
[[pre_tool]]
name = "same"
command = "echo user"
match = { tool = " bash " }
[[session_start]]
name = "start"
command = "echo start"
"#,
    )
    .unwrap();
    assert_eq!(
        result(&registry, "hooks/list", Value::Null).await["hooks"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let (cwd, _memory) = project(&fixture, "alpha", 1);
    let hooks = project_hooks_toml(&cwd);
    fs::write(
        &hooks,
        r#"
[[pre_tool]]
name = "same"
command = "if ("
match = { tool = " " }
timeout_ms = 250
[[session_end]]
name = "end"
command = "echo end"
"#,
    )
    .unwrap();
    let before = snapshot(&fixture.root);
    assert_eq!(
        result(&registry, "hooks/list", Value::Null).await,
        json!({"hooks":[
            {"name":"same","event":"pre_tool","command":"if (","source":"project","tool":"*","timeout_ms":250},
            {"name":"same","event":"pre_tool","command":"echo user","source":"user","tool":"bash","timeout_ms":5000},
            {"name":"start","event":"session_start","command":"echo start","source":"user","tool":"*","timeout_ms":5000},
            {"name":"end","event":"session_end","command":"echo end","source":"project","tool":"*","timeout_ms":5000}
        ]})
    );
    assert_eq!(snapshot(&fixture.root), before);
    fs::write(&hooks, "[broken").unwrap();
    error(&registry, "hooks/list", Value::Null, -32603).await;
}

fn audit_row(ts: i64, sid: &str, hook: &str) -> AuditRow {
    AuditRow {
        schema_version: 1,
        ts,
        entry: AuditEntry {
            session_id: sid.to_owned(),
            event: Event::PreTool,
            hook: hook.to_owned(),
            tool: "bash".to_owned(),
            exit_code: 2,
            denied: true,
            duration_ms: 5,
            reason: "fixture".to_owned(),
            injected_bytes: Some(7),
        },
    }
}

#[tokio::test]
async fn audit_browse_filters_before_tail_and_tolerates_bad_or_unterminated_rows() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    assert_eq!(
        result(&registry, "hooks/audit/tail", Value::Null).await,
        json!({"entries":[]})
    );
    let cwd = fixture.root.join("project-without-manifest");
    let main = session(&fixture, &cwd, "");
    let fork = session(&fixture, &cwd, &main);
    let other = session(&fixture, &fixture.root, "");
    let mut lines = [
        audit_row(1, &main, "at-second"),
        audit_row(2, "", "unattributed"),
        audit_row(2, &fork, "fork"),
        audit_row(3, &other, "other-project"),
        audit_row(3, "../invalid", "bad-sid"),
        audit_row(3, &main, "main"),
    ]
    .map(|row| serde_json::to_string(&row).unwrap())
    .to_vec();
    lines.insert(2, "{\"broken\"".to_owned());
    let path = fixture.paths.hooks_audit_log();
    fs::write(&path, lines.join("\n")).unwrap();
    let expected = json!({"entries":[
        {"ts":"1970-01-01T00:00:02Z","event":"pre_tool","hook":"fork","session_id":fork,
            "duration_ms":5,"exit_code":2,"denied":true,"tool":"bash","reason":"fixture","injected_bytes":7},
        {"ts":"1970-01-01T00:00:03Z","event":"pre_tool","hook":"main","session_id":main,
            "duration_ms":5,"exit_code":2,"denied":true,"tool":"bash","reason":"fixture","injected_bytes":7}
    ]});
    let args = json!({"project_id":project_id(&cwd),"from_ts":"1970-01-01T01:00:01.1+01:00","limit":2,"follow":false});
    assert_eq!(result(&registry, "hooks/audit/tail", args).await, expected);
    let fractional =
        json!({"project_id":project_id(&cwd),"from_ts":"1970-01-01T00:00:01.0000000001Z"});
    assert_eq!(
        result(&registry, "hooks/audit/tail", fractional).await,
        expected
    );
    let args = json!({"project_id":project_id(&cwd),"from_ts":"1970-01-01T00:00:01.000Z"});
    let inclusive = result(&registry, "hooks/audit/tail", args).await;
    assert_eq!(inclusive["entries"][0]["hook"], "at-second");
    assert_eq!(inclusive["entries"].as_array().unwrap().len(), 3);
    assert_eq!(
        result(
            &registry,
            "hooks/audit/tail",
            json!({"project_id":"0123456789abcdef"})
        )
        .await,
        json!({"entries":[]})
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), lines.join("\n"));
    assert!(AuditLog::with_clock(&fixture.paths, || 0).read().is_err());
}

#[tokio::test]
async fn audit_tail_bounds_each_line_and_validates_time_limits_and_versions() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    for params in [
        json!({"limit":0}),
        json!({"limit":1001}),
        json!({"limit":-1}),
        json!({"limit":"50"}),
        json!({"follow":true}),
        json!({"from_ts":"yesterday"}),
        json!({"from_ts":"1970-01-01 00:00:00Z"}),
        json!({"from_ts":"1970-01-01T00:00:00.+00:00"}),
        json!({"project_id":"../bad"}),
    ] {
        error(&registry, "hooks/audit/tail", params, -32602).await;
    }
    let path = fixture.paths.hooks_audit_log();
    let log = (0..1100)
        .map(|index| {
            let mut row = audit_row(i64::from(index), "", &index.to_string());
            row.entry.reason = "r".repeat(950);
            serde_json::to_string(&row).unwrap() + "\n"
        })
        .collect::<String>();
    assert!(log.len() > 1024 * 1024);
    fs::write(&path, &log).unwrap();
    for (params, count, first) in [
        (Value::Null, 100, "1000"),
        (json!({"limit":1}), 1, "1099"),
        (json!({"limit":1000}), 1000, "100"),
    ] {
        let tail = result(&registry, "hooks/audit/tail", params).await;
        assert_eq!(tail["entries"].as_array().unwrap().len(), count);
        assert_eq!(tail["entries"][0]["hook"], first);
        assert_eq!(tail["entries"][count - 1]["hook"], "1099");
    }
    let mut row = audit_row(0, "", "boundary");
    row.entry.reason.clear();
    let mut line = serde_json::to_string(&row).unwrap();
    line.push_str(&" ".repeat(1024 * 1024 - line.len() - 1));
    line.push('\n');
    fs::write(&path, &line).unwrap();
    assert_eq!(
        result(&registry, "hooks/audit/tail", Value::Null).await["entries"][0]["hook"],
        "boundary"
    );
    line.insert(0, ' ');
    fs::write(&path, &line).unwrap();
    error(&registry, "hooks/audit/tail", Value::Null, -32603).await;
    for invalid in [json!({}), json!({"schema_version":2})] {
        fs::write(&path, invalid.to_string()).unwrap();
        error(&registry, "hooks/audit/tail", Value::Null, -32603).await;
    }
    fs::write(
        &path,
        serde_json::to_string(&audit_row(i64::MAX, "", "outside-calendar")).unwrap(),
    )
    .unwrap();
    error(&registry, "hooks/audit/tail", Value::Null, -32603).await;
}
