use super::*;

#[tokio::test]
async fn malformed_filter_shapes_never_authorize_a_draft() {
    let f = Fixture::new();
    f.save(NOW - 1, procedural("first"));
    f.save(NOW - 2, procedural("second"));
    f.chat.queue([
        Reply::Text(one_candidate()),
        r#"["ACCEPT","positional"]"#.into(),
        Reply::Text(one_candidate()),
        r#"{"decision":{"ACCEPT":null}}"#.into(),
    ]);
    f.arm(0);
    batch(&f.hook()).await;
    assert_eq!(
        aggregate_funnel(&f.entries(), None, NOW),
        funnel(&[("L0", "PASS", 2), ("L3", "ERROR", 2)])
    );
    assert!(f.drafts.list_all_drafts().unwrap().is_empty());
}

#[tokio::test]
async fn telemetry_reports_each_funnel_event_without_counting_skill_usage() {
    let f = Fixture::new();
    install_fixture(
        &f,
        "existing-skill",
        "Unrelated navigation configuration",
        "Installed steps",
    );
    let qa = f.save(NOW - 2, vec![message("user", "What's the weather?")]);
    let procedural = f.save(NOW - 1, procedural("procedure"));
    f.chat.queue([
        Reply::Text(
            json!([
                candidate("Bad_Name", DESC, EVIDENCE),
                candidate("bad-evidence", DESC, "fabricated quote"),
                candidate("existing-skill", DESC, EVIDENCE),
                candidate("repair-modal", DESC, EVIDENCE),
            ])
            .to_string(),
        ),
        ACCEPT.into(),
    ]);
    f.arm(0);
    batch(&f.hook()).await;

    let entries = f.entries();
    assert_eq!(
        aggregate_funnel(&entries, None, NOW),
        funnel(&[
            ("L0", "DROP", 1),
            ("L0", "PASS", 1),
            ("shape", "REJECT", 1),
            ("evidence", "REJECT", 1),
            ("L2", "REJECT", 1),
            ("L3", "ACCEPT", 1),
            ("L4", "DRAFT", 1),
        ])
    );
    let attribution = entries
        .iter()
        .map(|row| {
            (
                row.stage.as_str(),
                row.skill.as_str(),
                row.session_id.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        attribution,
        [
            ("L0", "(session)", &*procedural),
            ("L0", "(session)", &*qa),
            ("shape", "Bad_Name", &*procedural),
            ("evidence", "bad-evidence", &*procedural),
            ("L2", "existing-skill", &*procedural),
            ("L3", "repair-modal", &*procedural),
            ("L4", "repair-modal", &*procedural),
        ]
    );
    for row in &entries {
        assert_eq!(row.schema_version, 1);
        assert_eq!(row.ts, NOW);
        assert_eq!(row.provider, "distill-auto");
        assert_eq!(row.model, "deepseek-flash");
        assert_eq!(row.project_id, project_id(&f.cwd));
    }
    assert!(aggregate_calls(&entries, None, NOW).is_empty());
    assert_eq!(
        idle_skills(&f.skills.read().unwrap(), &entries, TTL, NOW),
        idle_skills(&f.skills.read().unwrap(), &[], TTL, NOW)
    );

    let side = f.draft("repair-modal");
    assert_eq!(side.status, "weak");
    assert_eq!(side.recurrence, 1);
    assert_eq!(side.suggested_scope, "project");
    assert_eq!(side.sources[0].session_id, procedural);
    assert_eq!(side.sources[0].project_id, project_id(&f.cwd));
    assert_eq!(side.sources[0].at, NOW);
    assert_eq!(side.evidence, [EVIDENCE]);
    assert_eq!(side.filter_trace[0].stage, "L3");
    assert_eq!(side.filter_trace[0].verdict, "ACCEPT");
    assert_eq!(side.filter_trace.len(), 1);
    let generator = side.generator.unwrap();
    assert_eq!(generator.model, "deepseek-flash");
    assert_eq!(generator.prompt_rev, "skill-distill-v1");
    let reopened = DraftStore::new(f.root.join("skills"), None);
    assert_eq!(reopened.list_all_drafts().unwrap().len(), 1);
    assert!(reopened.list_drafts().unwrap().is_empty());
    let (loaded, _) = skill::load(&LoadOptions {
        project_dir: Some(f.cwd.clone()),
        user_skills_dir: Some(f.root.join("skills")),
    });
    assert!(loaded.get("repair-modal").is_none());
}

#[tokio::test]
async fn malformed_extract_filter_error_and_filter_reject_have_distinct_outcomes() {
    let f = Fixture::new();
    f.save(NOW - 3, procedural("rejected"));
    f.save(NOW - 2, procedural("filter error"));
    let extract_error = f.save(NOW - 1, procedural("extract error"));
    f.chat.queue([
        "bad extraction".into(),
        Reply::Text(one_candidate()),
        Reply::Error,
        Reply::Text(one_candidate()),
        REJECT.into(),
    ]);
    f.arm(0);
    batch(&f.hook()).await;
    let rows = f.entries();
    assert_eq!(
        aggregate_funnel(&rows, None, NOW),
        funnel(&[
            ("L0", "PASS", 3),
            ("L1", "ERROR", 1),
            ("L3", "ERROR", 1),
            ("L3", "REJECT", 1),
        ])
    );
    let error = rows.iter().find(|row| row.stage == "L1").unwrap();
    assert_eq!(error.skill, "(session)");
    assert_eq!(error.session_id, extract_error);
    assert!(f.drafts.list_all_drafts().unwrap().is_empty());
}

#[tokio::test]
async fn grey_candidates_send_the_matched_skill_body_and_retain_the_trace() {
    let f = Fixture::new();
    install_fixture(
        &f,
        "existing-skill",
        "abcdefghij",
        "reference procedure marker",
    );
    f.save(NOW - 1, procedural("source"));
    f.chat.queue([
        Reply::Text(
            json!([{
                "name": "reviewable-candidate",
                "description": "abcdefghij",
                "body": "klmnopqrstuv",
                "evidence": [EVIDENCE],
            }])
            .to_string(),
        ),
        ACCEPT.into(),
    ]);
    f.arm(0);
    batch(&f.hook()).await;
    let requests = f.chat.request_bodies();
    assert_eq!(requests.len(), 2);
    assert!(!requests[0].contains("reference procedure marker"));
    assert!(requests[1].contains("reference procedure marker"));
    let side = f.draft("reviewable-candidate");
    let [accept, grey] = side.filter_trace.as_slice() else {
        panic!("expected both L3 acceptance and L2 context");
    };
    assert_eq!((&*accept.stage, &*accept.verdict), ("L3", "ACCEPT"));
    assert_eq!((&*grey.stage, &*grey.verdict), ("L2", "GREY"));
    assert!(grey.reason.contains("existing-skill"));
}
