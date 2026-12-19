use super::*;

#[tokio::test]
async fn extraction_and_filter_timeouts_skip_only_their_local_work() {
    let f = Fixture::new();
    f.save(NOW - 2, procedural("second session"));
    let timed_out = f.save(NOW - 1, procedural("first session"));
    let extracting = Arc::new(Notify::new());
    let filtering = Arc::new(Notify::new());
    f.chat.queue([
        Reply::Stall(extracting.clone()),
        Reply::Text(
            json!([
                candidate("timed-out", DESC, EVIDENCE),
                candidate("survives", "Rotate staging access logs", EVIDENCE),
            ])
            .to_string(),
        ),
        Reply::Stall(filtering.clone()),
        ACCEPT.into(),
    ]);
    f.arm(0);
    let hook = f.hook();
    tokio::time::pause();
    start(&hook).await;
    extracting.notified().await;
    tokio::time::advance(Duration::from_secs(89)).await;
    assert_eq!(f.chat.request_bodies().len(), 1);
    tokio::time::advance(Duration::from_secs(1)).await;
    filtering.notified().await;
    tokio::time::advance(Duration::from_secs(59)).await;
    assert_eq!(f.chat.request_bodies().len(), 3);
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();
    finish(&hook).await;
    let rows = f.entries();
    assert_eq!(
        aggregate_funnel(&rows, None, NOW),
        funnel(&[
            ("L0", "PASS", 2),
            ("L1", "ERROR", 1),
            ("L3", "ERROR", 1),
            ("L3", "ACCEPT", 1),
            ("L4", "DRAFT", 1),
        ])
    );
    assert!(
        rows.iter()
            .any(|row| row.stage == "L1" && row.session_id == timed_out)
    );
    assert!(
        rows.iter()
            .any(|row| row.stage == "L3" && row.skill == "timed-out" && row.verdict == "ERROR")
    );
    assert_eq!(f.draft("survives").recurrence, 1);
}

#[tokio::test]
async fn batch_deadline_cuts_the_last_request_short_and_runs_gc() {
    let f = Fixture::new();
    f.clock.store(NOW - TTL - 1, Ordering::SeqCst);
    f.seed_draft("expired", "Expired draft", NOW - TTL - 1);
    f.clock.store(NOW, Ordering::SeqCst);
    for i in 1..=8 {
        f.save(NOW - i, procedural("history"));
    }
    let gates: Vec<_> = (0..7).map(|_| Arc::new(Notify::new())).collect();
    f.chat
        .queue(gates.iter().map(|gate| Reply::Stall(gate.clone())));
    f.arm(0);
    let hook = f.hook();
    tokio::time::pause();
    start(&hook).await;
    for gate in &gates[..6] {
        gate.notified().await;
        tokio::time::advance(Duration::from_secs(90)).await;
    }
    gates[6].notified().await;
    tokio::time::advance(Duration::from_secs(59)).await;
    assert!(hook.is_running().await);
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();
    finish(&hook).await;
    assert_eq!(f.chat.request_bodies().len(), 7);
    assert_eq!(
        aggregate_funnel(&f.entries(), None, NOW),
        funnel(&[("L0", "PASS", 8), ("L1", "ERROR", 7),])
    );
    assert!(f.drafts.list_all_drafts().unwrap().is_empty());
}

#[tokio::test]
async fn shutdown_cancels_the_inflight_filter_and_joins_gc_before_returning() {
    let f = Fixture::new();
    f.clock.store(NOW - TTL - 1, Ordering::SeqCst);
    f.seed_draft("expired", "Expired draft", NOW - TTL - 1);
    f.clock.store(NOW, Ordering::SeqCst);
    f.save(NOW - 2, procedural("next history"));
    f.save(NOW - 1, procedural("inflight history"));
    let filtering = Arc::new(Notify::new());
    f.chat.queue([
        Reply::Text(one_candidate()),
        Reply::Stall(filtering.clone()),
    ]);
    f.arm(0);
    let hook = f.hook();
    start(&hook).await;
    tokio::time::timeout(Duration::from_secs(10), filtering.notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), hook.shutdown())
        .await
        .unwrap();
    assert!(!hook.is_running().await);
    assert_eq!(
        aggregate_funnel(&f.entries(), None, NOW),
        funnel(&[("L0", "PASS", 2), ("L3", "ERROR", 1),])
    );
    assert_eq!(f.chat.request_bodies().len(), 2);
    assert!(f.drafts.list_all_drafts().unwrap().is_empty());
    let state = SkillDistillState::load(&f.cycle_dir()).unwrap();
    assert_eq!(state.last_distill_at, NOW);
    assert_eq!(state.sessions_since_distill, 0);
}

#[tokio::test]
async fn concurrent_starts_count_the_next_cycle_while_the_real_batch_waits_on_the_model() {
    let f = Fixture::new();
    f.save(NOW - 1, procedural("history"));
    let extracting = Arc::new(Notify::new());
    f.chat.queue([Reply::Stall(extracting.clone())]);
    f.arm(0);
    let hook = f.hook();
    tokio::time::timeout(Duration::from_secs(10), start(&hook))
        .await
        .expect("session start waited for extraction");
    tokio::time::timeout(Duration::from_secs(10), extracting.notified())
        .await
        .expect("batch did not enter extraction");
    let reset = SkillDistillState::load(&f.cycle_dir()).unwrap();
    assert_eq!(reset.last_distill_at, NOW);
    assert_eq!(reset.sessions_since_distill, 0);

    tokio::join!(start(&hook), start(&hook), start(&hook));
    let pending = SkillDistillState::load(&f.cycle_dir()).unwrap();
    assert_eq!(pending.last_distill_at, NOW);
    assert_eq!(pending.sessions_since_distill, 3);
    assert_eq!(f.chat.request_bodies().len(), 1);
    hook.shutdown().await;
    assert_eq!(SkillDistillState::load(&f.cycle_dir()).unwrap(), pending);
}
