#![cfg(feature = "feishu")]

use arbitrate_surfaces::controlplane::{
    ConvID, FakeFrontend, Frontend, Inbound, Reply, ServeConfig, feishu::FeishuFrontend, serve,
};
use arbitrate_tools::cancel::CancelSource;
use std::{sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::timeout};

#[tokio::test]
async fn tagged_frontend_fans_in_without_sharing_the_native_id() {
    let feishu = Arc::new(FeishuFrontend::default());
    let fake = Arc::new(FakeFrontend::default());
    for i in 0..5 {
        feishu.queue("same", format!("remote{i}")).unwrap();
        fake.push(Inbound {
            conv: ConvID::new("fake", "same").unwrap(),
            text: format!("local{i}"),
            sender: "same".into(),
            event_id: String::new(),
            direct_at: true,
        })
        .unwrap();
    }
    let (stop, signal) = CancelSource::new();
    let sources: Vec<Arc<dyn Frontend>> = vec![feishu.clone(), fake];
    let (tx, mut rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(serve(
        signal.clone(),
        sources,
        move |_, msg: Inbound| {
            tx.send((msg.conv.to_string(), msg.text)).unwrap();
            async {}
        },
        ServeConfig::default(),
    ));
    timeout(Duration::from_secs(10), async {
        let mut items = Vec::new();
        for _ in 0..10 {
            items.push(rx.recv().await.unwrap());
        }
        stop.cancel();
        task.await.unwrap().unwrap();
        assert!(rx.recv().await.is_none());
        for i in 0..5 {
            assert!(items.contains(&("fake:same".to_owned(), format!("local{i}"))));
            assert!(items.contains(&("feishu:same".to_owned(), format!("remote{i}"))));
        }
    })
    .await
    .unwrap();
    let error = feishu
        .send(
            signal,
            &ConvID::new("feishu", "same").unwrap(),
            Reply { text: "out".into() },
        )
        .await
        .unwrap_err();
    assert!(error.0.contains("not implemented"));
}

#[tokio::test]
async fn cancel_when_channel_is_full() {
    let feishu = FeishuFrontend::default();
    feishu.queue("test", "first").unwrap();
    feishu.queue("test", "next").unwrap();
    let (stop, signal) = CancelSource::new();
    let (tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(async move { feishu.run(signal, tx).await });
    timeout(Duration::from_secs(5), async {
        while rx.is_empty() {
            assert!(!run.is_finished());
            tokio::task::yield_now().await;
        }
        stop.cancel();
        run.await.unwrap().unwrap();
        assert_eq!(rx.recv().await.unwrap().text, "first");
        assert!(rx.recv().await.is_none());
    })
    .await
    .unwrap();
}
