#[path = "support/http.rs"]
mod http;
mod memory_support;
mod support;
use arbitrate_agent::session::{SessionBuilder, Storage};
use arbitrate_state::{
    memory::{DreamState, Entry, ProjectMemory},
    session::{Session, Store},
    soul::Soul,
};
use arbitrate_tools::{cancel::CancelSource, permission::Preference};
use serde_json::json;
use std::{fs, process::Command, sync::Arc, time::Duration};

#[test]
fn root_session_cadence() {
    for value in ["yes", "off"] {
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "exercise", "--nocapture"])
            .env("TEST_DREAM", value)
            .env("SEEK_AUTO_DREAM", value)
            .env("SEEK_AUTO_DREAM_SESSIONS", "2")
            .env("SEEK_AUTO_SKILL_DISTILL", "off")
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
    }
}

#[tokio::test]
async fn exercise() {
    let Ok(value) = std::env::var("TEST_DREAM") else {
        return;
    };
    const NOW: i64 = 1_800_000_000;
    let f = memory_support::Fixture::new();
    let project = Arc::new(f.open(NOW));
    project
        .add(Entry::new("note", "specific", "observed"), NOW)
        .unwrap();
    let store = Store::at(f.paths.sessions()).unwrap();
    let path = DreamState::path(&f.paths);
    let (_source, cancel) = CancelSource::new();
    let build = |cfg| {
        let mut b = SessionBuilder::new(&f.paths, &f.cwd, cfg, Preference::Deny, "date").unwrap();
        b.memory.clock = Arc::new(|| NOW);
        b.memory.auto_distill = false;
        b.memory.project = Some(project.clone());
        b
    };
    let create = || Storage::Create {
        store: store.clone(),
        session: Session::new("model", "", "", false, false).unwrap(),
    };
    let response = |content: &str| http::Reply::Json {
        status: 200,
        body: json!({"choices":[{"message":{"role":"assistant","content":content}}]}).to_string(),
    };
    let server = http::MockHttp::start(vec![
        response(r#"[{"trait":"durable","sources":["a","b"]}]"#),
        response("[]"),
    ]);
    let mut no_project = build(http::deep(&server));
    no_project.memory.project = None;
    no_project
        .start(create(), &cancel)
        .await
        .unwrap()
        .shutdown()
        .await;
    build(support::Script::new(vec![]).config())
        .start(create(), &cancel)
        .await
        .unwrap()
        .shutdown()
        .await;
    build(http::deep(&server))
        .start(Storage::Memory(None), &cancel)
        .await
        .unwrap()
        .shutdown()
        .await;
    assert!(!path.exists());
    let start = |storage| build(http::deep(&server)).start(storage, &cancel);
    let rt = start(create()).await.unwrap();
    let id = rt.id.clone();
    rt.shutdown().await;
    if value == "off" {
        assert!(!path.exists());
        return;
    }
    assert_eq!(DreamState::load(&f.paths).unwrap().sessions_since_dream, 1);
    let resumed = Storage::Save(store.open_for_resume(&id).unwrap().writer);
    start(resumed).await.unwrap().shutdown().await;
    let state = DreamState::load(&f.paths).unwrap();
    assert_eq!(state.sessions_since_dream, 0);
    assert_eq!(state.last_dream_at, Some(NOW));
    assert!(server.requests.lock().unwrap().is_empty());
    // SessionStart must follow provider changes, even when the runtime is reused.
    let mut switched = start(create()).await.unwrap();
    let before_switch = DreamState::load(&f.paths).unwrap();
    switched
        .set_lane_with_assets(
            support::Script::new(vec![]).config().lane,
            "other",
            &f.paths,
        )
        .unwrap();
    switched
        .reset_for_new(&cancel, None, None, |_| None)
        .await
        .unwrap();
    assert_eq!(DreamState::load(&f.paths).unwrap(), before_switch);
    switched.shutdown().await;
    let mut switched = build(support::Script::new(vec![]).config())
        .start(create(), &cancel)
        .await
        .unwrap();
    switched
        .set_lane_with_assets(http::deep(&server).lane, "deepseek-flash", &f.paths)
        .unwrap();
    switched
        .reset_for_new(&cancel, None, None, |_| None)
        .await
        .unwrap();
    assert_eq!(DreamState::load(&f.paths).unwrap(), state);
    switched.shutdown().await;

    let other = f.root.join("other");
    fs::create_dir(&other).unwrap();
    ProjectMemory::load_or_create(&f.paths, &other, NOW).unwrap();
    for n in 1..=2 {
        start(create()).await.unwrap().shutdown().await;
        let rt = start(create()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if server.requests.lock().unwrap().len() >= n
                    && Soul::load_from_paths(&f.paths)
                        .unwrap()
                        .pending
                        .contains("durable")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        rt.shutdown().await;
        let request = http::body(&server, n - 1);
        let prompt = request["messages"][1]["content"].as_str().unwrap();
        assert!(prompt.contains("specific"));
        assert!(!prompt.contains("session tails"));
        assert!(!prompt.contains("(0 entries)"));
        assert_eq!(DreamState::load(&f.paths).unwrap(), state);
    }
    // A response that never ends must not hold up SessionStart or shutdown.
    let (sender, disconnected) = std::sync::mpsc::channel();
    let stalled = http::MockHttp::start(vec![http::Reply::SseUntilDisconnect {
        chunks: vec![" ".into()],
        body_sent: None,
        disconnected: sender,
    }]);
    start(create()).await.unwrap().shutdown().await;
    let rt = tokio::time::timeout(
        Duration::from_secs(2),
        build(http::deep(&stalled)).start(create(), &cancel),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while stalled.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(DreamState::load(&f.paths).unwrap(), state);
    tokio::time::timeout(Duration::from_secs(2), rt.shutdown())
        .await
        .unwrap();
    tokio::task::spawn_blocking(move || disconnected.recv_timeout(Duration::from_secs(5)))
        .await
        .unwrap()
        .unwrap();

    for bad in ["bad", r#"{"schema_version":99,"sessions_since_dream":1}"#] {
        fs::write(&path, bad).unwrap();
        start(create()).await.unwrap().shutdown().await;
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}
