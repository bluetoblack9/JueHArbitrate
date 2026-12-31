use arbitrate_surfaces::controlplane::{
    BoxFuture, ConvID, EXIT_CLEAN, EXIT_DRAIN_INCOMPLETE, EXIT_FRONTENDS_DOWN, FakeFrontend,
    Frontend, FrontendError, Inbound, ServeConfig, ServeError, ServeSource, exit_code, serve,
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc};

#[derive(Debug, Clone)]
struct TestMsg {
    src: String,
    conv: String,
    seq: usize,
}

fn conv_msgs(src: &str, native: &str, n: usize) -> Vec<TestMsg> {
    (0..n)
        .map(|seq| TestMsg {
            src: src.to_owned(),
            conv: format!("{src}:{native}"),
            seq,
        })
        .collect()
}

struct FakeSource {
    name: String,
    msgs: Vec<TestMsg>,
    err: Option<String>,
    crash_after_push: bool,
    wedge_on_cancel: bool,
    pushed: Arc<Notify>,
}

impl FakeSource {
    fn new(name: &str, msgs: Vec<TestMsg>) -> Self {
        Self {
            name: name.to_owned(),
            msgs,
            err: None,
            crash_after_push: false,
            wedge_on_cancel: false,
            pushed: Arc::new(Notify::new()),
        }
    }
}

impl ServeSource<TestMsg> for FakeSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<TestMsg>,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            for m in &self.msgs {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        if !self.wedge_on_cancel {
                            return Ok(());
                        }
                    }
                    res = inbound.send(m.clone()) => {
                        if res.is_err() {
                            return Ok(());
                        }
                    }
                }
            }
            self.pushed.notify_waiters();
            if self.crash_after_push {
                return Err(FrontendError(
                    self.err.clone().unwrap_or_else(|| "boom".into()),
                ));
            }
            if self.wedge_on_cancel {
                // Deliberately ignore cancel to test bounded DrainWait return.
                std::future::pending::<()>().await;
                return Ok(());
            }
            cancel.cancelled().await;
            if let Some(err) = &self.err {
                return Err(FrontendError(err.clone()));
            }
            Ok(())
        })
    }
}

// Mirrors upstream TestServe_FanInNoCrossTalk.
#[tokio::test]
async fn serve_fan_in_no_cross_talk() {
    const PER: usize = 100;
    let fa = FakeSource::new("fa", conv_msgs("fa", "chat-1", PER));
    let fb = FakeSource::new("fb", conv_msgs("fb", "chat-1", PER));
    let fa_pushed = Arc::clone(&fa.pushed);
    let fb_pushed = Arc::clone(&fb.pushed);
    let fa_wait = fa_pushed.notified();
    let fb_wait = fb_pushed.notified();
    tokio::pin!(fa_wait);
    tokio::pin!(fb_wait);
    fa_wait.as_mut().enable();
    fb_wait.as_mut().enable();

    let recorded = Arc::new(Mutex::new(Vec::<TestMsg>::new()));
    let rec_h = Arc::clone(&recorded);
    let (cancel_src, cancel_sig) = CancelSource::new();
    let task = tokio::spawn(async move {
        serve(
            cancel_sig,
            vec![fa, fb],
            move |_hc, m| {
                let rec = Arc::clone(&rec_h);
                async move {
                    rec.lock().unwrap().push(m);
                }
            },
            ServeConfig {
                queue_depth: 8,
                ..ServeConfig::default()
            },
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(fa_wait, fb_wait);
    })
    .await
    .expect("sources did not finish pushing");

    cancel_src.cancel();
    let res = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("serve did not return")
        .unwrap();
    assert!(res.is_ok(), "clean shutdown expected, got {res:?}");

    let msgs = recorded.lock().unwrap().clone();
    assert_eq!(msgs.len(), 2 * PER);
    let mut per_src: HashMap<String, usize> = HashMap::new();
    for m in msgs {
        assert_eq!(m.conv, format!("{}:chat-1", m.src));
        assert!(m.seq < PER);
        *per_src.entry(m.src).or_default() += 1;
    }
    assert_eq!(per_src.get("fa"), Some(&PER));
    assert_eq!(per_src.get("fb"), Some(&PER));
}

// Mirrors upstream TestServe_DrainLetsInFlightHandlersFinish.
#[tokio::test]
async fn serve_drain_lets_in_flight_handlers_finish() {
    const N: usize = 6;
    let fa = FakeSource::new("fa", conv_msgs("fa", "c", N));
    let pushed = Arc::clone(&fa.pushed);
    let wait_pushed = pushed.notified();
    tokio::pin!(wait_pushed);
    wait_pushed.as_mut().enable();

    let finished = Arc::new(AtomicUsize::new(0));
    let cancelled = Arc::new(AtomicUsize::new(0));
    let fin_h = Arc::clone(&finished);
    let can_h = Arc::clone(&cancelled);

    let (cancel_src, cancel_sig) = CancelSource::new();
    let task = tokio::spawn(async move {
        serve(
            cancel_sig,
            vec![fa],
            move |hc, _m| {
                let fin = Arc::clone(&fin_h);
                let can = Arc::clone(&can_h);
                async move {
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_millis(80)) => {
                            fin.fetch_add(1, Ordering::SeqCst);
                        }
                        () = hc.cancelled() => {
                            can.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }
            },
            ServeConfig {
                drain_wait: Duration::from_secs(5),
                handler_grace: Duration::from_secs(2),
                ..ServeConfig::default()
            },
        )
        .await
    });

    wait_pushed.await;
    cancel_src.cancel();
    let res = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(res.is_ok(), "want Ok, got {res:?}");
    assert_eq!(finished.load(Ordering::SeqCst), N);
    assert_eq!(cancelled.load(Ordering::SeqCst), 0);
}

// Mirrors upstream TestServe_DrainDeadlineDropsAndCancels.
#[tokio::test]
async fn serve_drain_deadline_drops_and_cancels() {
    const N: usize = 4;
    let fa = FakeSource::new("fa", conv_msgs("fa", "c", N));
    let pushed = Arc::clone(&fa.pushed);
    let wait_pushed = pushed.notified();
    tokio::pin!(wait_pushed);
    wait_pushed.as_mut().enable();

    let aborted = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicUsize::new(0));
    let ab_h = Arc::clone(&aborted);
    let fin_h = Arc::clone(&finished);

    let (cancel_src, cancel_sig) = CancelSource::new();
    let start = Instant::now();
    let task = tokio::spawn(async move {
        serve(
            cancel_sig,
            vec![fa],
            move |hc, _m| {
                let ab = Arc::clone(&ab_h);
                let fin = Arc::clone(&fin_h);
                async move {
                    tokio::select! {
                        () = tokio::time::sleep(Duration::from_secs(5)) => {
                            fin.fetch_add(1, Ordering::SeqCst);
                        }
                        () = hc.cancelled() => {
                            ab.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }
            },
            ServeConfig {
                drain_wait: Duration::from_millis(200),
                handler_grace: Duration::from_millis(200),
                ..ServeConfig::default()
            },
        )
        .await
    });

    wait_pushed.await;
    cancel_src.cancel();
    let err = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(err, ServeError::DrainIncomplete);
    assert_eq!(exit_code(Some(&err)), EXIT_DRAIN_INCOMPLETE);
    assert_eq!(aborted.load(Ordering::SeqCst), N);
    assert_eq!(finished.load(Ordering::SeqCst), 0);
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "shutdown exceeded bound: {:?}",
        start.elapsed()
    );
}

// Mirrors upstream TestServe_WedgedWriterBoundedReturn.
#[tokio::test]
async fn serve_wedged_writer_bounded_return() {
    let mut fa = FakeSource::new("wedged", conv_msgs("wedged", "c", 3));
    fa.wedge_on_cancel = true;
    let pushed = Arc::clone(&fa.pushed);
    let wait_pushed = pushed.notified();
    tokio::pin!(wait_pushed);
    wait_pushed.as_mut().enable();

    let count = Arc::new(AtomicUsize::new(0));
    let count_h = Arc::clone(&count);
    let (cancel_src, cancel_sig) = CancelSource::new();
    let start = Instant::now();
    let task = tokio::spawn(async move {
        serve(
            cancel_sig,
            vec![fa],
            move |_hc, _m| {
                let c = Arc::clone(&count_h);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            },
            ServeConfig {
                drain_wait: Duration::from_millis(180),
                handler_grace: Duration::from_millis(180),
                ..ServeConfig::default()
            },
        )
        .await
    });

    wait_pushed.await;
    cancel_src.cancel();
    let err = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("wedged frontend hung serve")
        .unwrap()
        .unwrap_err();
    assert_eq!(err, ServeError::DrainIncomplete);
    assert_eq!(exit_code(Some(&err)), EXIT_DRAIN_INCOMPLETE);
    assert_eq!(count.load(Ordering::SeqCst), 3);
    assert!(start.elapsed() < Duration::from_secs(2));
}

// Mirrors upstream TestServe_FrontendDownOthersKeepServing.
#[tokio::test]
async fn serve_frontend_down_others_keep_serving() {
    let mut bad = FakeSource::new("bad", conv_msgs("bad", "c", 2));
    bad.err = Some("transport died".into());
    bad.crash_after_push = true;
    let bad_pushed = Arc::clone(&bad.pushed);
    let wait_bad = bad_pushed.notified();
    tokio::pin!(wait_bad);
    wait_bad.as_mut().enable();

    let good = FakeSource::new("good", conv_msgs("good", "c", 4));
    let good_pushed = Arc::clone(&good.pushed);
    let wait_good = good_pushed.notified();
    tokio::pin!(wait_good);
    wait_good.as_mut().enable();

    let count = Arc::new(AtomicUsize::new(0));
    let count_h = Arc::clone(&count);
    let (cancel_src, cancel_sig) = CancelSource::new();
    let task = tokio::spawn(async move {
        serve(
            cancel_sig,
            vec![bad, good],
            move |_hc, _m| {
                let c = Arc::clone(&count_h);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                }
            },
            ServeConfig::default(),
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(wait_bad, wait_good);
    })
    .await
    .expect("both sources must push before cancel");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !task.is_finished(),
        "surviving frontend must keep serve alive"
    );

    cancel_src.cancel();
    let res = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(
        res.is_ok(),
        "clean cancel with surviving frontend returns Ok: {res:?}"
    );
    assert_eq!(count.load(Ordering::SeqCst), 6);
}

// Mirrors upstream TestServe_AllFrontendsDownStillDrains (await self-exit BEFORE dropping cancel_src).
#[tokio::test]
async fn serve_all_frontends_down_still_drains() {
    let mut fa = FakeSource::new("fa", conv_msgs("fa", "chat-1", 3));
    fa.err = Some("boom a".into());
    fa.crash_after_push = true;
    let mut fb = FakeSource::new("fb", conv_msgs("fb", "chat-1", 3));
    fb.err = Some("boom b".into());
    fb.crash_after_push = true;

    let count = Arc::new(AtomicUsize::new(0));
    let count_h = Arc::clone(&count);
    let (cancel_src, cancel_sig) = CancelSource::new();
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        serve(
            cancel_sig,
            vec![fa, fb],
            move |_hc, _m| {
                let c = Arc::clone(&count_h);
                async move {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    c.fetch_add(1, Ordering::SeqCst);
                }
            },
            ServeConfig {
                handler_grace: Duration::from_secs(2),
                ..ServeConfig::default()
            },
        ),
    )
    .await
    .expect("serve did not return after all frontends crashed")
    .unwrap_err();

    drop(cancel_src);
    assert_eq!(err, ServeError::FrontendsDown);
    assert_eq!(exit_code(Some(&err)), EXIT_FRONTENDS_DOWN);
    assert_eq!(count.load(Ordering::SeqCst), 6);
}

// Rust reinforcement: all frontends crash AND slow handler exceeds handler_grace -> FrontendsDownAndDrainIncomplete -> exit 1.
#[tokio::test]
async fn serve_all_frontends_down_plus_drain_incomplete_exits_1() {
    let mut fa = FakeSource::new("fa", conv_msgs("fa", "c", 1));
    fa.err = Some("boom".into());
    fa.crash_after_push = true;

    let (_cancel_src, cancel_sig) = CancelSource::new();
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        serve(
            cancel_sig,
            vec![fa],
            move |_hc, _m| async move {
                // Ignores cancellation past handler_grace.
                tokio::time::sleep(Duration::from_secs(5)).await;
            },
            ServeConfig {
                drain_wait: Duration::from_millis(120),
                handler_grace: Duration::from_millis(120),
                ..ServeConfig::default()
            },
        ),
    )
    .await
    .expect("serve did not bound wedged handler")
    .unwrap_err();
    assert_eq!(err, ServeError::FrontendsDownAndDrainIncomplete);
    assert_eq!(exit_code(Some(&err)), EXIT_DRAIN_INCOMPLETE);
}

// Mirrors upstream TestServe_RejectsBadConfigs.
#[tokio::test]
async fn serve_rejects_bad_configs() {
    let (_src, sig) = CancelSource::new();

    // Empty source list.
    let err = serve::<TestMsg, FakeSource, _, _>(
        sig.clone(),
        vec![],
        |_hc, _m| async {},
        ServeConfig::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ServeError::NoFrontends(_)));
    assert_eq!(exit_code(Some(&err)), EXIT_FRONTENDS_DOWN);

    // Empty frontend name.
    let err = serve(
        sig.clone(),
        vec![FakeSource::new("", vec![])],
        |_hc, _m| async {},
        ServeConfig::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ServeError::NoFrontends(_)));
    assert_eq!(exit_code(Some(&err)), EXIT_FRONTENDS_DOWN);

    // Duplicate frontend names (crosstalk prevention).
    let err = serve(
        sig,
        vec![FakeSource::new("fa", vec![]), FakeSource::new("fa", vec![])],
        |_hc, _m| async {},
        ServeConfig::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ServeError::NoFrontends(ref s) if s.contains("duplicate")));
    assert_eq!(exit_code(Some(&err)), EXIT_FRONTENDS_DOWN);
}

// Mirrors upstream TestServe_AlreadyCancelledCtx.
#[tokio::test]
async fn serve_already_cancelled_ctx() {
    let fa = FakeSource::new("fa", conv_msgs("fa", "c", 2));
    let fb = FakeSource::new("fb", conv_msgs("fb", "c", 2));
    let (cancel_src, cancel_sig) = CancelSource::new();
    cancel_src.cancel();

    let start = Instant::now();
    let res = tokio::time::timeout(
        Duration::from_secs(3),
        serve(
            cancel_sig,
            vec![fa, fb],
            |_hc, _m| async {},
            ServeConfig {
                drain_wait: Duration::from_secs(1),
                handler_grace: Duration::from_secs(1),
                ..ServeConfig::default()
            },
        ),
    )
    .await
    .expect("serve hung on pre-cancelled ctx");
    assert!(res.is_ok(), "pre-cancelled must exit clean, got {res:?}");
    assert_eq!(exit_code(res.as_ref().err()), EXIT_CLEAN);
    assert!(start.elapsed() < Duration::from_secs(2));
}

// Mirrors upstream TestExitCode_Mapping.
#[test]
fn exit_code_mapping_table() {
    assert_eq!(exit_code(None), EXIT_CLEAN);
    assert_eq!(
        exit_code(Some(&ServeError::DrainIncomplete)),
        EXIT_DRAIN_INCOMPLETE
    );
    assert_eq!(
        exit_code(Some(&ServeError::FrontendsDown)),
        EXIT_FRONTENDS_DOWN
    );
    assert_eq!(
        exit_code(Some(&ServeError::NoFrontends("duplicate".into()))),
        EXIT_FRONTENDS_DOWN
    );
    assert_eq!(
        exit_code(Some(&ServeError::FrontendsDownAndDrainIncomplete)),
        EXIT_DRAIN_INCOMPLETE
    );
    assert_eq!(
        exit_code(Some(&ServeError::Other("anything else".into()))),
        EXIT_DRAIN_INCOMPLETE
    );
}

// Verifies zero-adapter `Arc<dyn Frontend>` driving `serve()` directly.
#[tokio::test]
async fn serve_accepts_arc_dyn_frontend_directly() {
    let fe = Arc::new(FakeFrontend::new("fake"));
    fe.push(Inbound {
        conv: ConvID::new("fake", "c1").unwrap(),
        text: "hello".into(),
        sender: "u".into(),
        event_id: "e1".into(),
        direct_at: true,
    })
    .unwrap();

    let seen = Arc::new(AtomicUsize::new(0));
    let seen_h = Arc::clone(&seen);
    let (cancel_src, cancel_sig) = CancelSource::new();
    let src: Arc<dyn Frontend> = fe.clone();
    let task = tokio::spawn(async move {
        serve(
            cancel_sig,
            vec![src],
            move |_hc, _msg| {
                let s = Arc::clone(&seen_h);
                async move {
                    s.fetch_add(1, Ordering::SeqCst);
                }
            },
            ServeConfig::default(),
        )
        .await
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while seen.load(Ordering::SeqCst) < 1 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    cancel_src.cancel();
    assert!(task.await.unwrap().is_ok());
}
