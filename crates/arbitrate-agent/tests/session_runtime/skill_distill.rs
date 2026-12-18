use super::{Dir, Session, SessionBuilder, Storage, Store, http, opencode};
use arbitrate_core::{
    paths::{Paths, canonical_project_root},
    types::{Message, ToolCall},
};
use arbitrate_state::skill::{self, SkillSet};
use arbitrate_tools::{cancel::CancelSource, permission::Preference};
use std::{fs, process::Command, sync::Arc, time::Duration};

// Environment changes are private to a fresh test process, including on Windows.
#[test]
fn shared_start() {
    for enabled in ["yes", "off"] {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "skill_distill::exercise", "--nocapture"])
            .env("TEST_SKILL_CADENCE", enabled)
            .env("SEEK_AUTO_SKILL_DISTILL", enabled)
            .env("SEEK_SKILL_DISTILL_MODEL", "test-distiller")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    }
}

#[tokio::test]
async fn exercise() {
    let Ok(value) = std::env::var("TEST_SKILL_CADENCE") else {
        return;
    };
    let enabled = value == "yes";
    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let paths = Paths::from_root(dir.0.join("home"));
    let path = paths.project_dir(&cwd).join("skill-distill-state.json");
    let store = Store::at(paths.sessions()).unwrap();
    let server = http::MockHttp::start(vec![http::Reply::Json {
        status: 200,
        body: r#"{"choices":[{"message":{"role":"assistant","content":"[]"}}]}"#.into(),
    }]);
    let (_, signal) = CancelSource::new();
    let build = |cfg| {
        let mut b = SessionBuilder::new(&paths, &cwd, cfg, Preference::Deny, "date").unwrap();
        b.memory.auto_distill = !enabled;
        b.memory.clock = Arc::new(|| 2000);
        b
    };
    let create = || Storage::Create {
        store: store.clone(),
        session: Session::new("model", "", "", false, false).unwrap(),
    };
    for (cfg, storage) in [
        (http::deep(&server), Storage::Memory(None)),
        (opencode(&server), create()),
    ] {
        let rt = build(cfg).start(storage, &signal).await.unwrap();
        rt.shutdown().await;
        assert!(!path.exists());
    }
    let rt = build(http::deep(&server))
        .start(create(), &signal)
        .await
        .unwrap();
    let id = rt.id.clone();
    rt.shutdown().await;
    if !enabled {
        assert!(!path.exists());
        return;
    }
    let state = || serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(state()["sessions_since_distill"], 1);
    let resumed = Storage::Save(store.open_for_resume(&id).unwrap().writer);
    let mut rt = build(http::deep(&server))
        .start(resumed, &signal)
        .await
        .unwrap();
    assert_eq!(state()["sessions_since_distill"], 2);
    let mut prior =
        Session::new("model", cwd.to_string_lossy().as_ref(), "", false, false).unwrap();
    for n in 0..10 {
        let id = format!("call-{n}");
        prior.messages.push(Message {
            role: "assistant".into(),
            tool_calls: vec![ToolCall {
                id: id.clone(),
                name: "read".into(),
                arguments: "{}".into(),
                ..Default::default()
            }],
            ..Default::default()
        });
        prior.messages.push(Message {
            role: "tool".into(),
            tool_call_id: id,
            content: "ok".into(),
            ..Default::default()
        });
    }
    drop(store.create_committed_at(prior, 1000).unwrap());
    fs::write(
        &path,
        br#"{"schema_version":1,"last_distill_at":0,"sessions_since_distill":7}"#,
    )
    .unwrap();
    let reload = Box::new(|| {
        let mut set = SkillSet::new();
        set.add(
            skill::parse(
                b"---\nname: just-reloaded\ndescription: New instructions\n---\n\nSteps\n",
                "test",
            )
            .unwrap(),
        );
        Ok(Arc::new(set))
    });
    rt.reset_for_new(&signal, None, Some(reload), |_| None)
        .await
        .unwrap();
    assert_eq!(state()["sessions_since_distill"], 0);
    assert_eq!(state()["last_distill_at"], 2000);
    tokio::time::timeout(Duration::from_secs(5), async {
        while server.requests.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let request = http::body(&server, 0);
    assert_eq!(request["model"], "test-distiller");
    assert!(
        request["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("just-reloaded")
    );
    rt.shutdown().await;
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    let bad = br#"{"schema_version":2,"last_distill_at":0,"sessions_since_distill":7}"#;
    fs::write(&path, bad).unwrap();
    let rt = build(http::deep(&server))
        .start(create(), &signal)
        .await
        .unwrap();
    let warnings = rt.shutdown().await;
    assert_eq!(
        warnings
            .iter()
            .filter(|w| w.contains("skill-distill-state.json"))
            .count(),
        1
    );
    assert_eq!(fs::read(path).unwrap(), bad);
}
