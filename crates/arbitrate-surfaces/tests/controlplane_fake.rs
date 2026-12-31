use arbitrate_surfaces::controlplane::{ConvID, FakeFrontend, Frontend, Inbound, Reply};
use arbitrate_tools::cancel::CancelSource;
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Default, Clone)]
struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

impl SharedBuffer {
    fn as_string(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl io::Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Mirrors upstream TestFrontend_PortContract.
#[tokio::test]
async fn frontend_port_contract() {
    let fe = Arc::new(FakeFrontend::new("fake"));
    let port: Arc<dyn Frontend> = fe.clone();
    assert_eq!(port.name(), "fake");
    assert!(port.stream_sender().is_none());

    let conv = ConvID::new("fake", "c1").unwrap();
    let msg = Inbound {
        conv: conv.clone(),
        text: "ping".into(),
        sender: "u1".into(),
        event_id: "ev-1".into(),
        direct_at: true,
    };
    // Eager channel accepts push BEFORE run() starts.
    fe.push(msg.clone()).unwrap();

    let (cancel_src, cancel_sig) = CancelSource::new();
    let (tx, mut rx) = mpsc::channel(4);
    let port_run = Arc::clone(&port);
    let handle = tokio::spawn(async move { port_run.run(cancel_sig, tx).await });

    let got = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timed out waiting for inbound")
        .expect("channel closed prematurely");
    assert_eq!(got, msg);

    port.send(
        cancel_src.signal(),
        &conv,
        Reply {
            text: "pong".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        fe.sent(),
        vec![(
            conv,
            Reply {
                text: "pong".into()
            }
        )]
    );

    cancel_src.cancel();
    let res = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("run did not stop on cancel")
        .expect("run task panicked");
    assert!(res.is_ok());
}

// Mirrors upstream TestNewConvID.
#[test]
fn new_conv_id_validation_and_format() {
    let c = ConvID::new("feishu", "oc_123").expect("valid ConvID");
    assert_eq!(c.as_str(), "feishu:oc_123");
    assert_eq!(c.to_string(), "feishu:oc_123");
    assert_eq!(c.frontend_name(), "feishu");
    assert_eq!(c.native(), "oc_123");

    // Native ID may contain additional colons.
    let nested = ConvID::new("slack", "T1:C2:ts3").expect("colon inside native");
    assert_eq!(nested.frontend_name(), "slack");
    assert_eq!(nested.native(), "T1:C2:ts3");

    // Empty sides or colon inside frontend prefix rejected.
    assert!(ConvID::new("", "oc_123").is_none());
    assert!(ConvID::new("feishu", "").is_none());
    assert!(ConvID::new("a:b", "c").is_none());
}

// Mirrors upstream TestConvID_Split.
#[test]
fn conv_id_split_and_json_round_trip() {
    for (raw, want_front, want_native) in [
        ("feishu:oc_abc", "feishu", "oc_abc"),
        ("web:conv:with:colons", "web", "conv:with:colons"),
        ("a:b", "a", "b"),
    ] {
        let parsed = ConvID::parse(raw).expect("valid ConvID");
        assert_eq!(parsed.frontend_name(), want_front);
        assert_eq!(parsed.native(), want_native);

        let encoded = serde_json::to_string(&parsed).unwrap();
        assert_eq!(encoded, serde_json::to_string(raw).unwrap());
        let decoded: ConvID = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, parsed);
    }

    for bad in ["", "nocolon", ":native", "front:", ":"] {
        assert!(ConvID::parse(bad).is_none(), "expected None for {bad:?}");
        let encoded = serde_json::to_string(bad).unwrap();
        assert!(
            serde_json::from_str::<ConvID>(&encoded).is_err(),
            "expected JSON error for {bad:?}"
        );
    }
}

// Mirrors upstream TestConvID_CrossFrontendNoCollision.
#[test]
fn conv_id_cross_frontend_no_collision() {
    let a = ConvID::new("feishu", "room-42").unwrap();
    let b = ConvID::new("telegram", "room-42").unwrap();
    assert_ne!(a, b);
    assert_eq!(a.native(), b.native());

    let mut map = HashMap::new();
    map.insert(a.clone(), "proj-a");
    map.insert(b.clone(), "proj-b");
    assert_eq!(map.len(), 2);
    assert_eq!(map.get(&a), Some(&"proj-a"));
    assert_eq!(map.get(&b), Some(&"proj-b"));
}

#[tokio::test]
async fn fake_frontend_defaults_silent_writer_and_live_push() {
    let default_fe = FakeFrontend::default();
    assert_eq!(default_fe.name(), "fake");

    let empty_name = FakeFrontend::new("");
    assert_eq!(empty_name.name(), "fake");

    let buf = SharedBuffer::default();
    let writer: Arc<Mutex<Box<dyn io::Write + Send>>> = Arc::new(Mutex::new(Box::new(buf.clone())));
    let fe = Arc::new(FakeFrontend::new("custom").with_writer(writer));
    assert_eq!(fe.name(), "custom");

    let (cancel_src, cancel_sig) = CancelSource::new();
    let (tx, mut rx) = mpsc::channel(2);
    let fe_run = Arc::clone(&fe);
    let handle = tokio::spawn(async move { fe_run.run(cancel_sig, tx).await });

    let c1 = ConvID::new("custom", "1").unwrap();
    let c2 = ConvID::new("custom", "2").unwrap();
    fe.push(Inbound {
        conv: c1.clone(),
        text: "first".into(),
        sender: "s".into(),
        event_id: "e1".into(),
        direct_at: true,
    })
    .unwrap();
    fe.push(Inbound {
        conv: c2.clone(),
        text: "second".into(),
        sender: "s".into(),
        event_id: "e2".into(),
        direct_at: true,
    })
    .unwrap();

    let m1 = rx.recv().await.unwrap();
    let m2 = rx.recv().await.unwrap();
    assert_eq!(m1.text, "first");
    assert_eq!(m2.text, "second");

    fe.send(cancel_src.signal(), &c1, Reply { text: "r1".into() })
        .await
        .unwrap();
    fe.send(cancel_src.signal(), &c2, Reply { text: "r2".into() })
        .await
        .unwrap();

    assert_eq!(fe.sent().len(), 2);
    assert_eq!(buf.as_string(), "[custom:1] r1\n[custom:2] r2\n");

    fe.clear_sent();
    assert!(fe.sent().is_empty());

    cancel_src.cancel();
    assert!(handle.await.unwrap().is_ok());
}
