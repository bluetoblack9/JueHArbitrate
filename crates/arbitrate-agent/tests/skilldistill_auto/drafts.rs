use super::*;

#[tokio::test]
async fn same_name_published_after_listing_strengthens_the_winner_once() {
    let mut f = Fixture::new();
    let incoming = f.save(NOW - 1, procedural("arrived second"));
    f.chat.queue([Reply::Text(one_candidate()), ACCEPT.into()]);
    f.arm(0);
    // The store reads the clock after checking the candidate, before locking
    // and exclusively creating its directory. Publish the competing draft there.
    let winner = f.drafts.clone();
    let once = std::sync::Once::new();
    let original = b"---\nname: repair-modal\ndescription: Already published\n---\nWinner.\n";
    f.drafts = Arc::new(DraftStore::new(
        f.root.join("skills"),
        Some(Arc::new(move || {
            once.call_once(|| {
                let side = DraftSidecar {
                    schema_version: 1,
                    created_at: NOW - 1,
                    updated_at: NOW - 1,
                    status: "weak".into(),
                    recurrence: 1,
                    suggested_scope: "project".into(),
                    sources: vec![arbitrate_state::skillmgr::DraftSource {
                        session_id: "winner".into(),
                        project_id: String::new(),
                        at: NOW - 1,
                    }],
                    evidence: vec![],
                    filter_trace: vec![],
                    generator: None,
                };
                winner.write_draft(original, side).unwrap();
            });
            NOW
        })),
    ));
    batch(&f.hook()).await;
    let draft = f.drafts.read_draft("repair-modal").unwrap();
    assert_eq!(draft.md, original);
    let side = draft.side.unwrap();
    assert_eq!(side.status, "reviewable");
    assert_eq!(side.recurrence, 2);
    assert_eq!(side.sources[1].session_id, incoming);
    assert_eq!(
        aggregate_funnel(&f.entries(), None, NOW)["L4"]["STRENGTHEN"],
        1
    );
}

#[tokio::test]
async fn independent_batches_strengthen_once_per_session_and_preserve_markdown() {
    let f = Fixture::new();
    let first = f.save(NOW - 3, procedural("older first source"));
    let second = f.save(NOW - 1, procedural("newer first source"));
    f.chat.queue([
        Reply::Text(one_candidate()),
        ACCEPT.into(),
        Reply::Text(one_candidate()),
        ACCEPT.into(),
    ]);
    f.arm(0);
    let hook = f.hook();
    batch(&hook).await;
    let original = f.drafts.read_draft("repair-modal").unwrap();
    let side = original.side.as_ref().unwrap();
    assert_eq!(side.recurrence, 2);
    assert_eq!(side.status, "reviewable");
    assert_eq!(side.suggested_scope, "project");
    assert_eq!(
        side.sources
            .iter()
            .map(|source| source.session_id.as_str())
            .collect::<Vec<_>>(),
        [&*second, &*first]
    );

    let mut writer = f.store.open_for_resume(&first).unwrap().writer;
    writer.save_atomic_at(NOW).unwrap();
    drop(writer);
    f.clock.store(NOW + 1, Ordering::SeqCst);
    f.arm(NOW);
    f.chat.queue([Reply::Text(one_candidate()), ACCEPT.into()]);
    batch(&hook).await;
    assert_eq!(f.draft("repair-modal"), *side);
    assert_eq!(
        aggregate_funnel(&f.entries(), None, NOW + 1)["L4"]["STRENGTHEN"],
        2
    );

    let another = f.root.join("another-project");
    fs::create_dir(&another).unwrap();
    let third = f.save_session(
        another.to_str().unwrap(),
        "",
        NOW + 1,
        procedural("third independent source"),
    );
    f.clock.store(NOW + 2, Ordering::SeqCst);
    f.arm(NOW + 1);
    f.chat.queue([Reply::Text(one_candidate()), ACCEPT.into()]);
    batch(&f.hook_with(Arc::new(f.store.clone()), &another, &f.stats)).await;
    let detail = f.drafts.read_draft("repair-modal").unwrap();
    assert_eq!(detail.md, original.md);
    let side = detail.side.unwrap();
    assert_eq!(side.recurrence, 3);
    assert_eq!(side.status, "reviewable");
    assert_eq!(side.suggested_scope, "user");
    assert_eq!(side.sources[2].session_id, third);
    assert_eq!(side.sources[2].project_id, project_id(&another));
    assert_eq!(side.evidence, [EVIDENCE; 3]);
    assert_eq!(side.filter_trace.len(), 3);
}

#[tokio::test]
async fn an_earlier_description_match_takes_precedence_over_later_same_name() {
    let f = Fixture::new();
    f.seed_draft("earlier-similar", DESC, NOW - 30);
    f.seed_draft("repair-modal", "Other procedure", NOW - 20);
    let original = f.drafts.read_draft("earlier-similar").unwrap().md;
    f.save(NOW - 1, procedural("history"));
    f.chat.queue([Reply::Text(one_candidate()), ACCEPT.into()]);
    f.arm(0);
    batch(&f.hook()).await;
    let strengthened = f.drafts.read_draft("earlier-similar").unwrap();
    assert_eq!(strengthened.md, original);
    assert_eq!(strengthened.side.unwrap().recurrence, 2);
    assert_eq!(f.draft("repair-modal").recurrence, 1);
    assert_eq!(
        aggregate_funnel(&f.entries(), None, NOW)["L4"]["STRENGTHEN"],
        1
    );
}

#[tokio::test]
async fn a_broken_sidecar_is_preserved_and_a_stats_failure_does_not_block_new_drafts() {
    let f = Fixture::new();
    f.seed_draft("repair-modal", DESC, NOW);
    let detail = f.drafts.read_draft("repair-modal").unwrap();
    let sidecar = detail.info.dir.join(".distill.json");
    fs::write(&sidecar, b"broken").unwrap();
    f.save(NOW - 1, procedural("history"));
    f.chat.queue([
        Reply::Text(
            json!([
                candidate("repair-modal", DESC, EVIDENCE),
                candidate("another-skill", "Calibrate the terminal palette", EVIDENCE),
            ])
            .to_string(),
        ),
        ACCEPT.into(),
        ACCEPT.into(),
    ]);
    f.arm(0);
    batch(&f.hook()).await;
    assert_eq!(fs::read(sidecar).unwrap(), b"broken");
    assert_eq!(f.drafts.read_draft("repair-modal").unwrap().md, detail.md);
    assert_eq!(aggregate_funnel(&f.entries(), None, NOW)["L4"]["DRAFT"], 1);
    assert_eq!(aggregate_funnel(&f.entries(), None, NOW)["L4"].len(), 1);
    assert_eq!(f.draft("another-skill").recurrence, 1);

    let invalid_stats = f.root.join("blocked-stats");
    fs::create_dir(&invalid_stats).unwrap();
    f.clock.store(NOW + 1, Ordering::SeqCst);
    f.arm(NOW);
    f.save(NOW, procedural("new session despite bad stats path"));
    f.chat.queue([
        Reply::Text(json!([candidate("independent", "Issue a receipt", EVIDENCE)]).to_string()),
        ACCEPT.into(),
    ]);
    batch(&f.hook_with(Arc::new(f.store.clone()), &f.cwd, &invalid_stats)).await;
    assert_eq!(f.draft("independent").recurrence, 1);
    assert!(invalid_stats.is_dir());
}

struct FailedListing;

impl SessionReader for FailedListing {
    fn list_project(&self, _: &str) -> Result<Vec<SessionInfo>, SessionError> {
        Err(SessionError::Io {
            path: PathBuf::from("sessions"),
            source: io::Error::other("list failed"),
        })
    }

    fn load(&self, _: &str) -> Result<Session, SessionError> {
        panic!("no load after a listing failure")
    }
}

#[tokio::test]
async fn listing_failure_still_collects_expired_drafts_and_applies_capacity() {
    let f = Fixture::new();
    f.clock.store(NOW - TTL - 1, Ordering::SeqCst);
    f.seed_draft("expired", "Expired draft", NOW - TTL - 1);
    f.clock.store(NOW - TTL, Ordering::SeqCst);
    f.seed_draft("exact-age", "Exact age draft", NOW - TTL);
    f.clock.store(NOW, Ordering::SeqCst);
    f.arm(0);
    let hook = f.hook_with(Arc::new(FailedListing), &f.cwd, &f.stats);
    batch(&hook).await;
    let drafts = f.drafts.list_all_drafts().unwrap();
    assert_eq!(
        drafts
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["exact-age"]
    );
    assert!(!f.stats.exists());
    assert!(f.chat.request_bodies().is_empty());

    for i in 0..10 {
        f.seed_draft(&format!("new-{i}"), "New draft", NOW);
    }
    f.arm(NOW);
    batch(&hook).await;
    let drafts = f.drafts.list_all_drafts().unwrap();
    assert_eq!(drafts.len(), 10);
    assert!(drafts.iter().all(|entry| entry.name.starts_with("new-")));
}
