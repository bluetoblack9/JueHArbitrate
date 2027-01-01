mod web_support;

use arbitrate_core::paths::Paths;
use arbitrate_surfaces::controlplane::*;
use arbitrate_tools::cancel::CancelSource;
use serde_json::json;
use web_support::*;

#[tokio::test]
async fn fanout_voice_and_overlapping_runs_do_not_steal_the_closeout() {
    let tmp = TempDir::new("voice-stream");
    let s = start(&Paths::from_root(tmp.path())).await;
    let conv = ConvID::new("web", "chat").unwrap();
    let (_, signal) = CancelSource::new();
    let push = s.web.push_handle();
    push.reply(&conv, "dropped");
    let mut a = events(s.addr, "/events?conv=chat").await;
    let mut b = events(s.addr, "/events?conv=chat").await;
    let mut c = events(s.addr, "/events?conv=other").await;
    let fe = s.web.for_run().unwrap();
    let stream = fe.stream_sender().unwrap();
    for (reasoning, delta) in [(true, "secret"), (false, "visible")] {
        stream
            .send_stream(
                signal.clone(),
                &conv,
                RunEvent {
                    kind: "text_delta".into(),
                    reasoning,
                    delta: delta.into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    push.voice(&conv, "heard");
    push.voice_error(&conv, "failed");
    push.reply(&conv, "voice reply");
    fe.send(
        signal,
        &conv,
        Reply {
            text: "authoritative".into(),
        },
    )
    .await
    .unwrap();
    for sub in [&mut a, &mut b] {
        let (name, first) = sub.next().await;
        assert_eq!(name, "delta");
        assert_eq!(first["text"], "visible");
        assert_eq!(first["run"].as_str().unwrap().len(), 32);
        assert_eq!(sub.next().await, ("voice".into(), json!({"text":"heard"})));
        assert_eq!(
            sub.next().await,
            ("voice-error".into(), json!({"error":"failed"}))
        );
        assert_eq!(
            sub.next().await,
            ("".into(), json!({"conv":"web:chat","text":"voice reply"}))
        );
        assert_eq!(
            sub.next().await,
            (
                "".into(),
                json!({"conv":"web:chat","text":"authoritative","run":first["run"]})
            )
        );
    }
    push.reply(&ConvID::new("web", "other").unwrap(), "only other");
    assert_eq!(c.next().await.1["text"], "only other");
    drop(a);
    let mut new_tab = events(s.addr, "/events?conv=chat").await;
    push.reply(&conv, "fresh");
    assert_eq!(new_tab.next().await.1["text"], "fresh");
    s.stop().await;
}

#[tokio::test]
async fn events_validate_before_streaming() {
    let tmp = TempDir::new("events");
    let s = start(&Paths::from_root(tmp.path())).await;
    assert_eq!(
        request(s.addr, "GET", "/events", &[], b"").await.status,
        401
    );
    for invalid in ["bad%2Fconv", "a:b", "%E6%B5%8B", "%20", &"x".repeat(65)] {
        let r = request(
            s.addr,
            "GET",
            &format!("/events?conv={invalid}"),
            &[("Authorization", BEARER)],
            b"",
        )
        .await;
        assert_eq!(r.status, 400);
        assert_eq!(r.headers["content-type"], "application/json");
    }
    s.stop().await;
}

#[tokio::test]
async fn failed_tool_keeps_only_public_fields_and_run_survives_reconnect() {
    let tmp = TempDir::new("tool");
    let s = start(&Paths::from_root(tmp.path())).await;
    let mut tab = events(s.addr, "/events").await;
    let conv = ConvID::new("web", "default").unwrap();
    let (_, sig) = CancelSource::new();
    let stream = s.web.stream_sender().unwrap();
    stream
        .send_stream(
            sig.clone(),
            &conv,
            RunEvent {
                kind: "tool_end".into(),
                name: "read".into(),
                id: "x".into(),
                error: "secret".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (name, tool) = tab.next().await;
    assert_eq!(name, "tool");
    let run = &tool["run"];
    assert!(run.is_string());
    assert_eq!(
        tool,
        json!({"run":run,"id":"x","name":"read","phase":"end"})
    );
    drop(tab);
    let mut tab = events(s.addr, "/events").await;
    s.web
        .send(
            sig,
            &conv,
            Reply {
                text: "done".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        tab.next().await.1,
        json!({"conv":"web:default","text":"done","run":run})
    );
    s.stop().await;
}

#[tokio::test]
async fn idle_connection_receives_heartbeat() {
    let tmp = TempDir::new("ping");
    let s = start(&Paths::from_root(tmp.path())).await;
    let mut tab = events(s.addr, "/events").await;
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(35), tab.frame())
            .await
            .unwrap(),
        ": ping\n\n"
    );
    s.stop().await;
}
