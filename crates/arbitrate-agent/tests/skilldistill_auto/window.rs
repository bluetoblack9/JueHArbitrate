use super::*;

#[tokio::test]
async fn window_caps_before_loading_and_leaves_the_current_second_for_next_batch() {
    let f = Fixture::new();
    let prev = NOW - 100;
    let old = f.save(prev - 2, vec![]);
    let edge = f.save(prev, vec![]);
    let too_old = f.save(prev - 1, vec![]);
    let uncapped_history = f.save(prev, vec![]);
    let (edge, uncapped_history) = if edge > uncapped_history {
        (edge, uncapped_history)
    } else {
        (uncapped_history, edge)
    };
    for second in prev + 1..prev + 47 {
        f.save(second, vec![]);
    }
    let mut tied = [f.save(NOW - 1, vec![]), f.save(NOW - 1, vec![])];
    tied.sort();
    let damaged = f.save(NOW - 2, vec![]);
    let damaged_path = f.root.join(format!("sessions/{damaged}.jsonl"));
    let mut damaged_bytes = fs::read(&damaged_path).unwrap();
    damaged_bytes.extend_from_slice(b"{");
    fs::write(&damaged_path, &damaged_bytes).unwrap();
    let other_project = f.save_session(f.root.to_str().unwrap(), "", NOW - 1, vec![]);
    let derived = f.save_session(f.cwd.to_str().unwrap(), &edge, NOW - 1, vec![]);

    f.arm(prev);
    let hook = f.hook();
    batch(&hook).await;
    let entries = f.entries();
    assert_eq!(entries.len(), 49);
    assert_eq!(entries[0].session_id, tied[1]);
    assert_eq!(entries[1].session_id, tied[0]);
    assert_eq!(entries.last().unwrap().session_id, edge);
    for excluded in [
        &old,
        &too_old,
        &uncapped_history,
        &damaged,
        &other_project,
        &derived,
    ] {
        assert!(!entries.iter().any(|row| row.session_id == *excluded));
    }
    assert_eq!(fs::read(damaged_path).unwrap(), damaged_bytes);

    // Publish one session and update an older one after this batch scanned.
    let late = f.save(NOW, vec![]);
    let mut writer = f.store.open_for_resume(&old).unwrap().writer;
    writer.save_atomic_at(NOW).unwrap();
    drop(writer);
    f.clock.store(NOW + 1, Ordering::SeqCst);
    f.arm(NOW);
    batch(&hook).await;
    let second_batch = f.entries();
    assert_eq!(second_batch.len(), 51);
    let mut same_second = [late, old];
    same_second.sort_by(|a, b| b.cmp(a));
    assert_eq!(
        second_batch[49..]
            .iter()
            .map(|row| row.session_id.as_str())
            .collect::<Vec<_>>(),
        same_second
    );

    f.clock.store(NOW + 2, Ordering::SeqCst);
    f.arm(NOW + 1);
    batch(&hook).await;
    assert_eq!(f.entries(), second_batch);
    assert!(f.chat.request_bodies().is_empty());
}

#[tokio::test]
async fn pitfall_histories_are_extracted_first_with_stable_order_inside_each_group() {
    let f = Fixture::new();
    f.save(NOW - 5, procedural("Pitfall: older boost"));
    f.save(NOW - 4, procedural("Pitfall: newer boost"));
    f.save(NOW - 2, procedural("older plain"));
    f.save(NOW - 1, procedural("newer plain"));
    f.chat.queue(["[]", "[]", "[]", "[]"].map(Reply::from));
    f.arm(0);
    batch(&f.hook()).await;
    let requests = f.chat.request_bodies();
    assert_eq!(requests.len(), 4);
    for (request, label) in requests.iter().zip([
        "Pitfall: newer boost",
        "Pitfall: older boost",
        "newer plain",
        "older plain",
    ]) {
        assert!(request.contains(label), "{request}");
    }
    assert_eq!(
        aggregate_funnel(&f.entries(), None, NOW),
        funnel(&[("L0", "PASS", 4)])
    );
}

struct ChangedAfterListing {
    store: Store,
    moved: String,
    derived: String,
    updated: String,
}

impl SessionReader for ChangedAfterListing {
    fn list_project(&self, project: &str) -> Result<Vec<SessionInfo>, SessionError> {
        self.store.list_project(project)
    }

    fn load(&self, id: &str) -> Result<Session, SessionError> {
        let mut session = self.store.load(id)?.session;
        if id == self.moved {
            session.cwd.clear();
        }
        if id == self.derived {
            session.parent_id.clone_from(&self.moved);
        }
        if id == self.updated {
            session.updated_at = NOW;
        }
        Ok(session)
    }
}

#[tokio::test]
async fn loaded_sessions_are_rechecked_against_the_selected_project_and_window() {
    let f = Fixture::new();
    let moved = f.save(NOW - 5, vec![]);
    let derived = f.save(NOW - 4, vec![]);
    let updated = f.save(NOW - 3, vec![]);
    let unchanged = f.save(NOW - 2, vec![]);
    let reader = ChangedAfterListing {
        store: f.store.clone(),
        moved,
        derived,
        updated,
    };
    f.arm(NOW - 5);
    batch(&f.hook_with(Arc::new(reader), &f.cwd, &f.stats)).await;
    let rows = f.entries();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, unchanged);
    assert_eq!((&*rows[0].stage, &*rows[0].verdict), ("L0", "DROP"));
}
