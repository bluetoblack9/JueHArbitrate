#[path = "support/host.rs"]
mod host;
mod support;

use arbitrate_core::paths::Paths;
use arbitrate_state::memory::{Entry, ProjectMemory};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Output};
use support::{
    TempRoot,
    mock_http::{MockHttp, Reply},
    snapshot_tree,
};

use arbitrate_core::types::Message;
use arbitrate_state::session::{Session, Store};

#[test]
fn sample_only_the_first_thirty_headers_and_last_ten_messages_before_projection() {
    let root = TempRoot::new("dream-tail");
    root.project("cwd");
    add_project(&root, "notes", Some(false));
    let store = Store::at(root.path.join("sessions")).unwrap();
    for _ in 0..31 {
        let mut s = Session::new_at("model", "", "", false, false, 100).unwrap();
        for i in 0..11 {
            s.messages.push(Message {
                role: if i == 1 { "system" } else { "user" }.into(),
                content: format!("raw[{i}]"),
                ..Default::default()
            });
        }
        store.create_committed_at(s, 100).unwrap();
    }
    let heads = store.list().unwrap().0;
    let broken = root
        .path
        .join("sessions")
        .join(format!("{}.jsonl", heads[0].id));
    let data = fs::read_to_string(&broken).unwrap();
    fs::write(
        &broken,
        format!("{}\ninvalid message\n", data.lines().next().unwrap()),
    )
    .unwrap();
    let before = snapshot_tree(&root.path);
    let server = MockHttp::start(vec![answer("[]")]);
    let bad = run(
        &root,
        &server,
        &["-dream", "-resume", &heads[0].id, "-continue"],
    );
    assert_eq!(bad.status.code(), Some(1), "{bad:?}");
    assert!(stderr(&bad).contains("resume"), "{bad:?}");
    let ok = run(
        &root,
        &server,
        &["-dream", "-resume", &heads[1].id, "-continue"],
    );
    assert!(ok.status.success(), "{ok:?}");
    assert!(stderr(&ok).contains("29 recent session(s)"), "{ok:?}");
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_str(&requests[0].body).unwrap();
    let prompt = body["messages"][1]["content"].as_str().unwrap();
    assert!(!prompt.contains("raw[0]") && !prompt.contains("raw[1]"));
    assert_eq!(prompt.matches("raw[2]").count(), 29);
    assert_eq!(prompt.matches("raw[10]").count(), 29);
    assert!(!prompt.contains(&heads[30].id));
    let ids: Vec<_> = prompt
        .lines()
        .filter_map(|l| l.strip_prefix("-- session ")?.strip_suffix(" --"))
        .collect();
    assert_eq!(
        ids,
        heads[1..30]
            .iter()
            .map(|h| h.id.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(snapshot_tree(&root.path), before);
}

#[test]
fn unsupported_lane_is_diagnosed_before_scanning() {
    let root = TempRoot::new("dream-provider");
    let out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
        .current_dir(root.project("cwd"))
        .env("SEEK_HOME", root.path.join("home"))
        .args([
            "-provider",
            "compatible",
            "-base-url",
            "http://127.0.0.1:1",
            "-model",
            "local",
            "-dream",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        stderr(&out).contains("-dream requires a DeepSeek API key"),
        "{out:?}"
    );
    assert!(out.stdout.is_empty());
}

#[test]
fn maintenance_uses_observation_dates_and_preserves_stable_and_custom_sections() {
    use arbitrate_agent::dream::{maintain_soul, parse_l_candidates};
    use arbitrate_state::soul::{Soul, estimate_tokens};
    use arbitrate_tools::cancel::CancelSource;
    let root = TempRoot::new("dream-maintenance");
    let paths = Paths::from_root(root.project("home"));
    let path = paths.root().join("soul.md");
    let stable = "- 用户保留的偏好\n".repeat(150);
    let raw = format!(
        "---\nschema_version: 1\nupdated_at: 1\n---\n\n## Stable\n\n{stable}\n## Notes\n\nKeep this note.\n\n## Pending\n"
    );
    fs::write(&path, &raw).unwrap();
    let items=parse_l_candidates(r#"[
        {"trait":"经常先写用例","sources":["a","b"],"first_seen":"2026-01-18T00:00:00Z"},
        {"trait":"经常先写用例再开发","sources":["c"]},
        {"trait":"重视文档","sources":["x","y","session:z"],"first_seen":"2026-01-01T00:00:00Z","last_seen":"2026-01-02T00:00:00Z"},
        {"trait":"偏好小步提交","sources":["a","b","c"],"first_seen":"2025-12-01T00:00:00Z","last_seen":"2026-01-01T00:00:00Z"},
        {"trait":"使用快捷键","sources":["a","b","c"]}
    ]"#).unwrap();
    let now =
        arbitrate_tools::routines::trigger::parse_rfc3339_to_unix_secs("2026-02-01T00:00:00Z")
            .unwrap();
    let (source, cancel) = CancelSource::new();
    source.cancel();
    assert!(maintain_soul(&paths, &items, now, &cancel).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    let (_source, cancel) = CancelSource::new();
    let saved = maintain_soul(&paths, &items, now, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(saved.promoted, 1);
    let soul = Soul::load(&path).unwrap();
    assert!(soul.raw.contains("Keep this note."));
    assert!(soul.stable.contains(stable.trim()));
    assert!(soul.stable.contains("经常先写用例"));
    assert!(estimate_tokens(&soul.stable_for_prompt()) <= 500);
    assert!(soul.pending.contains("重视文档"));
    assert!(soul.pending.contains("使用快捷键"));
    assert!(!soul.raw.contains("偏好小步提交"));
    let mut large = items[4].clone();
    large.why = "跨项目观察".repeat(1500);
    maintain_soul(&paths, &[large], now, &cancel).unwrap();
    assert!(estimate_tokens(&Soul::load(&path).unwrap().pending) <= 2000);
}

const TRAITS: &str =
    r#"[{"trait":"重视行为核对","why":"两处观察一致","sources":[" One ","session:other","One"]}]"#;

fn answer(content: &str) -> Reply {
    Reply::Json {
        status: 200,
        body: json!({"id":"dream","object":"chat.completion","created":0,"model":"deepseek-flash","choices":[{"index":0,"message":{"role":"assistant","content":content},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}).to_string(),
    }
}

fn add_project(root: &TempRoot, name: &str, entry: Option<bool>) -> ProjectMemory {
    let paths = Paths::from_root(root.path.join("home"));
    let project = ProjectMemory::load_or_create(&paths, &root.project_canonical(name), 1).unwrap();
    if let Some(stale) = entry {
        let mut entry: Entry = serde_json::from_value(json!({
            "schema_version":1,"name":"memory-entry","tagline":"specific evidence",
            "content":"multiline\nevidence","created_at":1,"updated_at":1
        }))
        .unwrap();
        entry.stale_since = stale.then_some(1);
        project.add(entry, 1).unwrap();
    }
    project
}

fn run(root: &TempRoot, server: &MockHttp, args: &[&str]) -> Output {
    root.project("cwd");
    host::command(root, server, args)
        .env("DEEPSEEK_API_KEY", "test-dream-key")
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

#[test]
fn unavailable_projects_never_start_inference() {
    let root = TempRoot::new("dream-projects");
    let server = MockHttp::start(vec![]);
    root.project("cwd");
    let before = snapshot_tree(&root.path);
    let result = run(&root, &server, &["-dream"]);
    assert!(result.status.success());
    assert!(stderr(&result).contains("no project memory"));
    assert_eq!(snapshot_tree(&root.path), before);

    let bad = root.project("home/projects/bad/memory");
    fs::write(bad.join("manifest.json"), "invalid").unwrap();
    root.project("home/projects/missing-manifest/memory");
    let result = run(&root, &server, &["-dream"]);
    assert!(result.status.success());
    assert!(stderr(&result).contains("no project memory"));

    add_project(&root, "empty", None);
    let result = run(&root, &server, &["-dream"]);
    assert!(result.status.success());
    assert!(stderr(&result).contains("all projects are empty"));
    assert!(server.requests.lock().unwrap().is_empty());

    let root = TempRoot::new("dream-bad-root");
    fs::write(
        root.project("home").join("projects"),
        "file in place of directory",
    )
    .unwrap();
    let result = run(&root, &server, &["-dream"]);
    assert_eq!(result.status.code(), Some(1));
    assert!(stderr(&result).contains("list projects"));
}

#[test]
fn preview_is_read_only_and_explicit_no_save_write_is_persistent() {
    let root = TempRoot::new("dream-soul");
    root.project("cwd");
    add_project(&root, "notes", Some(false));
    fs::write(
        root.project(".seek/projects/legacy").join("bait"),
        "legacy bait",
    )
    .unwrap();
    let server = MockHttp::start(vec![answer(TRAITS), answer(TRAITS), answer(TRAITS)]);
    let before = snapshot_tree(&root.path).unwrap();
    let result = run(&root, &server, &["--dream", "-model", "deepseek-v4-pro"]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(stdout(&result).contains("1 L-pending candidate"));
    assert!(stdout(&result).contains("One, session:other"));
    assert!(stdout(&result).contains("-dream-write"));
    assert!(stderr(&result).contains("1 project(s), 0 recent session(s)"));
    assert_eq!(snapshot_tree(&root.path).unwrap(), before);

    for _ in 0..2 {
        let result = run(&root, &server, &["-dream", "-dream-write", "-no-save"]);
        assert!(result.status.success(), "{}", stderr(&result));
        assert!(stdout(&result).contains("wrote 1 candidate"));
    }
    let soul = arbitrate_state::soul::Soul::load(&root.path.join("home/soul.md")).unwrap();
    assert_eq!(soul.pending.matches("重视行为核对").count(), 1);
    let mut after = snapshot_tree(&root.path).unwrap();
    after
        .remove(Path::new("home/soul.md"))
        .expect("the only explicit write");
    assert_eq!(after, before);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for request in requests.iter() {
        assert_eq!(request.path, "/chat/completions");
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body["model"], "deepseek-flash");
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["messages"].as_array().unwrap().len(), 2);
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("multiline evidence"));
        assert!(!user.contains("legacy bait"));
    }
}

#[test]
fn retry_and_restart_merge_observations_before_promoting_to_stable() {
    let root = TempRoot::new("dream-promote");
    root.project("cwd");
    add_project(&root, "notes", Some(false));
    let server = MockHttp::start(vec![
        Reply::Json {
            status: 503,
            body: r#"{"error":{"message":"retry once"}}"#.into(),
        },
        answer(
            r#"[{"trait":"固定偏好","sources":["a","b"],"first_seen":"2000-01-01T00:00:00Z"},{"trait":"重复来源","sources":["a"," A "]}]"#,
        ),
        answer(r#"[{"trait":"固定偏好","sources":["b","c"]}]"#),
    ]);
    let args = ["-dream", "-dream-write"];
    let first = run(&root, &server, &args);
    assert!(first.status.success(), "{first:?}");
    assert!(stdout(&first).contains("wrote 1 candidate"));
    assert!(!stdout(&first).contains("promoted"));
    let path = root.path.join("home/soul.md");
    let initial = arbitrate_state::soul::Soul::load(&path).unwrap();
    assert!(initial.pending.contains("固定偏好"));
    assert!(!initial.raw.contains("重复来源"));
    let second = run(&root, &server, &args);
    assert!(second.status.success(), "{second:?}");
    assert!(stdout(&second).contains("promoted 1 to Stable"));
    let saved = arbitrate_state::soul::Soul::load(&path).unwrap();
    assert!(saved.stable.contains("固定偏好") && saved.stable.contains("a, b, c"));
    assert!(!saved.pending.contains("固定偏好"));
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].body, requests[1].body);
}

#[test]
fn stale_project_triggers_dream_and_zero_candidates_skip_a_damaged_soul() {
    let root = TempRoot::new("dream-stale");
    root.project("cwd");
    let project = add_project(&root, "notes", Some(true));
    fs::write(root.path.join("home/soul.md"), "damaged soul").unwrap();
    let before = snapshot_tree(&root.path);
    let server = MockHttp::start(vec![answer("[]"), answer(TRAITS)]);
    let result = run(&root, &server, &["-dream", "-dream-write"]);
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(stdout(&result).contains("≥2-source threshold"));
    let result = run(&root, &server, &["-dream", "-dream-write"]);
    assert_eq!(result.status.code(), Some(1));
    assert!(stderr(&result).contains("missing frontmatter"));
    assert!(!stdout(&result).contains("wrote"));
    assert_eq!(snapshot_tree(&root.path), before);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0]
            .body
            .contains(&format!("-- project {} (1 entries) --", project.id()))
    );
    assert!(!requests[0].body.contains("specific evidence"));
}

#[test]
fn cancellation_drops_the_inflight_request_without_persisting() {
    use std::sync::{Arc, Condvar, Mutex};
    let root = TempRoot::new("dream-cancel");
    root.project("cwd");
    add_project(&root, "notes", Some(false));
    let before = snapshot_tree(&root.path);
    let marker = tempfile::tempdir().unwrap();
    let requested = marker.path().join("requested");
    let notify = requested.clone();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let gate = release.clone();
    let server = MockHttp::start_with(move |_| {
        fs::write(&notify, "").unwrap();
        Reply::PausedHeaders {
            release: gate.clone(),
        }
    });
    let result = host::command(&root, &server, &["-dream", "-dream-write"])
        .env("DEEPSEEK_API_KEY", "test-dream-key")
        .env("TEST_CANCEL_FILE", requested)
        .output()
        .unwrap();
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert_eq!(result.status.code(), Some(1));
    assert!(stderr(&result).contains("cancel"));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    assert_eq!(snapshot_tree(&root.path), before);
}
