use arbitrate_agent::skilldistill::auto_enabled_from;
use arbitrate_tools::cancel::CancelSource;

use super::*;

#[test]
fn feature_switch_is_opt_in_and_matches_only_the_truthy_spellings() {
    for input in [
        None,
        Some(""),
        Some(" \t "),
        Some("false"),
        Some("2"),
        Some("off"),
        Some("no"),
    ] {
        assert!(!auto_enabled_from(input), "{input:?}");
    }
    for input in [" 1 ", "TRUE", " yEs ", "oN\n"] {
        assert!(auto_enabled_from(Some(input)), "{input:?}");
    }
}

#[tokio::test]
async fn disabled_and_precancelled_starts_leave_persistent_state_alone() {
    let f = Fixture::new();
    let hook = f.hook();
    f.enabled.store(false, Ordering::SeqCst);
    start(&hook).await;
    assert!(!f.cycle_dir().exists());
    f.enabled.store(true, Ordering::SeqCst);
    let (source, signal) = CancelSource::new();
    source.cancel();
    start_with_cancel(&hook, Some(&signal)).await;
    assert!(!f.cycle_dir().exists());
    assert!(!hook.is_running().await);
    assert!(!f.stats.exists());
    assert!(f.chat.request_bodies().is_empty());

    start(&hook).await;
    assert_eq!(
        SkillDistillState::load(&f.cycle_dir())
            .unwrap()
            .sessions_since_distill,
        1
    );
}

#[tokio::test]
async fn count_and_time_cadence_respect_first_run_cutoff_and_clock_rollback() {
    const WEEK: i64 = 7 * 24 * 60 * 60;
    for (label, prev, count, due) in [
        ("first run", 0, 0, false),
        ("one second early", NOW - WEEK + 1, 0, false),
        ("exact boundary", NOW - WEEK, 0, true),
        ("clock rollback", NOW + 1, 0, false),
        ("count amid rollback", NOW + 1, 7, true),
        ("eighth start", 0, 7, true),
        ("both conditions", NOW - WEEK, 7, true),
    ] {
        let f = Fixture::new();
        SkillDistillState {
            last_distill_at: prev,
            sessions_since_distill: count,
            ..SkillDistillState::default()
        }
        .save(&f.cycle_dir())
        .unwrap();
        batch(&f.hook()).await;
        let saved = SkillDistillState::load(&f.cycle_dir()).unwrap();
        assert_eq!(
            (saved.last_distill_at, saved.sessions_since_distill),
            if due { (NOW, 0) } else { (prev, count + 1) },
            "{label}"
        );
    }
}

#[tokio::test]
async fn unreadable_or_unknown_cadence_state_warns_without_launch_and_can_retry() {
    let f = Fixture::new();
    f.save(NOW - 1, procedural("procedure"));
    f.arm(0);
    let path = f.cycle_dir().join("skill-distill-state.json");
    let incompatible = r#"{"schema_version":2,"last_distill_at":0,"sessions_since_distill":7}"#;
    fs::write(&path, incompatible).unwrap();
    let hook = f.hook();
    batch(&hook).await;
    assert_eq!(fs::read_to_string(&path).unwrap(), incompatible);
    {
        let warnings = f.warnings.lock().unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains(&path.display().to_string()));
    }
    assert!(f.chat.request_bodies().is_empty());

    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    batch(&hook).await;
    assert!(path.is_dir());
    {
        let warnings = f.warnings.lock().unwrap();
        assert_eq!(warnings.len(), 2);
        assert!(warnings[1].contains(&path.display().to_string()));
    }
    assert!(f.chat.request_bodies().is_empty());

    fs::remove_dir(&path).unwrap();
    f.arm(0);
    f.chat.queue(["[]".into()]);
    batch(&hook).await;
    assert_eq!(f.chat.request_bodies().len(), 1);
    assert_eq!(
        SkillDistillState::load(&f.cycle_dir())
            .unwrap()
            .last_distill_at,
        NOW
    );
}

#[cfg(unix)]
#[tokio::test]
async fn failed_cadence_publish_keeps_the_prior_count_and_can_retry() {
    let f = Fixture::new();
    f.save(NOW - 1, procedural("procedure"));
    f.arm(0);
    let target = f.root.join("alternate-cycle");
    fs::rename(f.cycle_dir(), &target).unwrap();
    std::os::unix::fs::symlink(&target, f.cycle_dir()).unwrap();

    let hook = f.hook();
    batch(&hook).await;
    assert_eq!(
        SkillDistillState::load(&target)
            .unwrap()
            .sessions_since_distill,
        7
    );
    {
        let warnings = f.warnings.lock().unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains(&f.cycle_dir().display().to_string()));
    }
    assert!(f.chat.request_bodies().is_empty());

    fs::remove_file(f.cycle_dir()).unwrap();
    fs::rename(target, f.cycle_dir()).unwrap();
    f.chat.queue(["[]".into()]);
    batch(&hook).await;
    assert_eq!(f.chat.request_bodies().len(), 1);
    assert_eq!(
        SkillDistillState::load(&f.cycle_dir())
            .unwrap()
            .sessions_since_distill,
        0
    );
}
