use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use arbitrate_core::paths::Paths;
use arbitrate_core::types::{Message, Usage};
use arbitrate_state::session::{Session, load_from};
use arbitrate_state::subagents::{Event, ListFilter, Status, SubagentStore, Tokens};
use serde_json::{Value, json};

#[path = "../../../tests/support/mod.rs"]
mod support;
use support::TempRoot;

const NOW: i64 = 1_768_991_445;
const PARENT: &str = "20260121-103045-1000000000000000";
const OTHER_PARENT: &str = "20260121-103045-2000000000000000";
const FIRST: &str = "20260121-103045-0000000000000001";
const SECOND: &str = "20260121-103045-0000000000000002";
const THIRD: &str = "20260121-103045-0000000000000003";
const FOURTH: &str = "20260121-103045-0000000000000004";

struct Fixture {
    _temp: TempRoot,
    paths: Paths,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempRoot::new("subagents");
        let project = fs::create_dir(temp.path.join("project"))
            .and_then(|()| temp.path.join("project").canonicalize())
            .unwrap();
        let paths = Paths::from_root(temp.path.join("state"));
        Self {
            _temp: temp,
            paths,
            project,
        }
    }

    fn store(&self) -> SubagentStore {
        SubagentStore::new(&self.paths, &self.project)
    }

    fn index(&self) -> PathBuf {
        self.paths.subagents_index(&self.project)
    }

    fn transcript(&self, sub_sid: &str) -> PathBuf {
        self.paths
            .subagent_session_dir(&self.project, PARENT, sub_sid)
            .unwrap()
            .join("transcript.jsonl")
    }
}

fn started(sub_sid: &str, parent_sid: &str, ts: i64, description: &str) -> Event {
    Event::started(
        sub_sid.to_owned(),
        ts,
        parent_sid.to_owned(),
        0,
        "explore".into(),
        description.into(),
        None,
    )
}

#[test]
fn fresh_project_reads_without_creating_state() {
    let f = Fixture::new();
    let store = f.store();
    let outcome = store.list_project(&ListFilter::default()).unwrap();
    assert!(outcome.subagents.is_empty());
    assert!(outcome.diagnostics.is_empty());
    assert_eq!(store.last_assistant(PARENT, FIRST).unwrap(), None);
    assert!(!f.paths.root().exists());
}

#[test]
fn index_folds_first_start_and_terminal_in_stable_order_after_restart() {
    let f = Fixture::new();
    let tokens = Tokens {
        prompt: 19,
        completion: 5,
        cache_hit: 13,
    };
    let store = f.store();
    for event in [
        Event::killed(FOURTH.into(), NOW),
        started(FIRST, PARENT, NOW, "original"),
        started(SECOND, PARENT, NOW, "same second"),
        started(THIRD, OTHER_PARENT, NOW + 1, "newer"),
        started(FIRST, OTHER_PARENT, NOW + 2, "duplicate"),
        Event::completed(FIRST.into(), NOW + 3, tokens),
        Event::failed(FIRST.into(), NOW + 4, "canceled".into()),
    ] {
        store.append_event(&event).unwrap();
    }

    let reopened = f.store();
    let all = reopened.list_project(&ListFilter::default()).unwrap();
    let ids: Vec<_> = all
        .subagents
        .iter()
        .map(|row| row.sub_sid.as_str())
        .collect();
    assert_eq!(ids, [THIRD, FIRST, SECOND]);
    assert_eq!(all.subagents[0].status, Status::Active);
    assert_eq!(all.subagents[1].description, "original");
    assert_eq!(all.subagents[1].status, Status::Completed);
    assert_eq!(all.subagents[1].ended_at, Some(NOW + 3));
    assert_eq!(all.subagents[1].tokens, Some(tokens));
    assert_eq!(all.subagents[1].reason, None);
    assert_eq!(all.diagnostics.len(), 1);

    let filtered = reopened
        .list_project(&ListFilter {
            parent_sid: Some(PARENT.into()),
            status: Some(Status::Completed),
        })
        .unwrap();
    assert_eq!(
        filtered
            .subagents
            .iter()
            .map(|row| row.sub_sid.as_str())
            .collect::<Vec<_>>(),
        [FIRST]
    );

    let rows: Vec<Value> = fs::read_to_string(f.index())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        rows[1],
        json!({
            "schema_version": 1, "event": "started", "sub_sid": FIRST, "ts": NOW,
            "parent_sid": PARENT, "parent_turn": 0, "type": "explore", "description": "original"
        })
    );
    assert_eq!(
        rows[5],
        json!({
            "schema_version": 1, "event": "completed", "sub_sid": FIRST, "ts": NOW + 3,
            "tokens": { "prompt": 19, "completion": 5, "cache_hit": 13 }
        })
    );
}

fn append_raw(path: &Path, bytes: &[u8]) {
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

#[test]
fn versioned_index_skips_bad_rows_and_reads_future_unknown_event_names() {
    let f = Fixture::new();
    let store = f.store();
    store
        .append_event(&started(FIRST, PARENT, NOW, "first"))
        .unwrap();
    append_raw(&f.index(), b"\n{invalid\n");
    append_raw(
        &f.index(),
        b"{\"schema_version\":1,\"event\":\"future-event\"}\n",
    );
    store
        .append_event(&started(SECOND, PARENT, NOW, "second"))
        .unwrap();
    assert_eq!(
        store
            .list_project(&ListFilter::default())
            .unwrap()
            .subagents
            .len(),
        2
    );
}

#[test]
fn mixed_version_index_is_readable_but_unchanged_on_refused_append() {
    let f = Fixture::new();
    let store = f.store();
    store
        .append_event(&started(FIRST, PARENT, NOW, "first"))
        .unwrap();
    append_raw(
        &f.index(),
        format!(
            "\n{{\"event\":\"started\",\"sub_sid\":\"{SECOND}\",\"ts\":\"2026-01-21T10:30:45Z\"}}\n\
             {{\"schema_version\":2,\"event\":\"killed\",\"sub_sid\":\"{FIRST}\",\"ts\":{NOW}}}\n\
             {{\"schema_version\":1,\"event\":\"failed\",\"sub_sid\":\"{FIRST}\",\"ts\":{NOW},\"reason\":\"canceled\"}}\n\
             {{\"schema_version\":1"
        )
        .as_bytes(),
    );
    let bytes = fs::read(f.index()).unwrap();
    let outcome = store.list_project(&ListFilter::default()).unwrap();
    assert_eq!(outcome.subagents.len(), 1);
    assert_eq!(outcome.subagents[0].status, Status::Failed);
    assert_eq!(outcome.subagents[0].reason.as_deref(), Some("canceled"));
    assert_eq!(outcome.diagnostics.len(), 2);
    assert!(
        store
            .append_event(&Event::killed(FIRST.into(), NOW))
            .is_err()
    );
    assert_eq!(fs::read(f.index()).unwrap(), bytes);
}

#[test]
fn projection_recognizes_orphaned_and_promoted_events() {
    let f = Fixture::new();
    let store = f.store();
    store
        .append_event(&started(FIRST, PARENT, NOW, "orphaned"))
        .unwrap();
    store
        .append_event(&started(SECOND, PARENT, NOW, "promoted"))
        .unwrap();
    append_raw(
        &f.index(),
        format!(
            "{{\"schema_version\":1,\"event\":\"orphaned\",\"sub_sid\":\"{FIRST}\",\"ts\":{NOW}}}\n\
             {{\"schema_version\":1,\"event\":\"promoted\",\"sub_sid\":\"{SECOND}\",\"ts\":{NOW}}}\n"
        )
        .as_bytes(),
    );
    let outcome = store.list_project(&ListFilter::default()).unwrap();
    assert_eq!(outcome.subagents[0].status, Status::Orphaned);
    assert_eq!(outcome.subagents[1].status, Status::Promoted);
}

#[test]
fn old_state_roots_are_left_untouched_when_creating_and_reading_records() {
    let f = Fixture::new();
    let old_home = f._temp.path.join(".seek");
    let old_index = Paths::from_root(old_home).subagents_index(&f.project);
    let old_project_config = f.project.join(".seek").join("subagents.jsonl");
    let bait = format!(
        "{}\n",
        json!({
            "schema_version": 1, "event": "started", "sub_sid": SECOND, "ts": NOW,
            "parent_sid": PARENT, "parent_turn": 0, "type": "explore", "description": "old root"
        })
    );
    for path in [&old_index, &old_project_config] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, &bait).unwrap();
    }

    let store = f.store();
    assert!(
        store
            .list_project(&ListFilter::default())
            .unwrap()
            .subagents
            .is_empty()
    );
    store
        .append_event(&started(FIRST, PARENT, NOW, "new"))
        .unwrap();
    let outcome = store.list_project(&ListFilter::default()).unwrap();
    assert_eq!(outcome.subagents[0].sub_sid, FIRST);
    for path in [&old_index, &old_project_config] {
        assert_eq!(fs::read_to_string(path).unwrap(), bait);
    }
}

const PROCESS_ROOT: &str = "ARBITRATE_SUBAGENT_TEST_STATE";
const PROCESS_PROJECT: &str = "ARBITRATE_SUBAGENT_TEST_PROJECT";
const PROCESS_GROUP: &str = "ARBITRATE_SUBAGENT_TEST_GROUP";

#[test]
fn append_helper() {
    let Some(root) = std::env::var_os(PROCESS_ROOT) else {
        return;
    };
    let project = PathBuf::from(std::env::var_os(PROCESS_PROJECT).unwrap());
    let group: u64 = std::env::var(PROCESS_GROUP).unwrap().parse().unwrap();
    let store = SubagentStore::new(&Paths::from_root(PathBuf::from(root)), &project);
    for offset in 0..20 {
        let sub_sid = format!("20260121-103045-{:016x}", 100 + group * 20 + offset);
        store
            .append_event(&started(&sub_sid, PARENT, NOW, "process"))
            .unwrap();
    }
}

struct AppendProcess(Child);

impl AppendProcess {
    fn run(fixture: &Fixture, group: usize) -> Self {
        Self(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "append_helper", "--quiet"])
                .env(PROCESS_ROOT, fixture.paths.root())
                .env(PROCESS_PROJECT, &fixture.project)
                .env(PROCESS_GROUP, group.to_string())
                .spawn()
                .unwrap(),
        )
    }

    fn wait(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                break;
            }
            assert!(Instant::now() < deadline, "append helper timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for AppendProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn processes_append_complete_events_without_committing_a_valid_unterminated_tail() {
    let f = Fixture::new();
    let store = f.store();
    store
        .append_event(&started(FIRST, PARENT, NOW, "committed"))
        .unwrap();
    let tail = json!({
        "schema_version": 1, "event": "started", "sub_sid": SECOND, "ts": NOW,
        "parent_sid": PARENT, "parent_turn": 0, "type": "explore", "description": "uncommitted"
    });
    append_raw(&f.index(), tail.to_string().as_bytes());
    assert_eq!(
        store
            .list_project(&ListFilter::default())
            .unwrap()
            .subagents
            .len(),
        1
    );

    let mut children: Vec<_> = (0..4).map(|n| AppendProcess::run(&f, n)).collect();
    for child in &mut children {
        child.wait();
    }
    let outcome = f.store().list_project(&ListFilter::default()).unwrap();
    assert_eq!(outcome.subagents.len(), 81);
    assert!(!outcome.subagents.iter().any(|row| row.sub_sid == SECOND));
    assert_eq!(fs::read_to_string(f.index()).unwrap().lines().count(), 81);
    assert!(f.index().with_file_name("subagents.jsonl.lock").is_file());
}

#[test]
fn transcript_publishes_complete_snapshot_then_refuses_to_replace_it() {
    let f = Fixture::new();
    let store = f.store();
    let sub_sid = store.allocate(PARENT, NOW).unwrap();
    let mut session = Session::new_at("glm-5.3", "/child", "role", false, true, NOW).unwrap();
    session.id = sub_sid.clone();
    session.messages = vec![
        Message {
            role: "user".into(),
            content: "task".into(),
            ..Message::default()
        },
        Message {
            role: "assistant".into(),
            content: "result".into(),
            ..Message::default()
        },
    ];
    session.turns = 1;
    session.tool_calls = 2;
    session.usage = Usage {
        prompt_tokens: 9,
        completion_tokens: 4,
        ..Usage::default()
    };
    session.cumulative_cost_usd = 0.0012;
    store
        .save_transcript(PARENT, &mut session, NOW + 1)
        .unwrap();
    let path = f.transcript(&sub_sid);
    let original = fs::read(&path).unwrap();
    let loaded = load_from(&path).unwrap().session;
    assert_eq!(loaded, session);
    assert_eq!(loaded.committed_message_count, 2);
    assert_eq!(loaded.updated_at, NOW + 1);
    assert_eq!(
        store.last_assistant(PARENT, &sub_sid).unwrap().as_deref(),
        Some("result")
    );
    assert!(path.with_file_name("transcript.jsonl.lock").is_file());
    assert!(!f.paths.sessions().exists());

    session.messages[1].content = "replacement".into();
    assert!(
        store
            .save_transcript(PARENT, &mut session, NOW + 2)
            .is_err()
    );
    assert_eq!(fs::read(path).unwrap(), original);
}

fn write_transcript(path: &Path, header: Value, messages: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("{header}\n")).unwrap();
    append_raw(path, messages);
}

fn header(id: &str, message_count: usize) -> Value {
    json!({
        "schema_version": 1, "id": id, "created_at": NOW, "updated_at": NOW,
        "committed_message_count": message_count
    })
}

#[test]
fn transcript_projection_never_replaces_corrupt_committed_lines_with_tail() {
    let f = Fixture::new();
    write_transcript(
        &f.transcript(FIRST),
        header(FIRST, 4),
        b"{\"role\":\"assistant\",\"content\":\"committed\"}\n\n{broken\n\
          {\"role\":\"assistant\"}\n{\"role\":\"assistant\",\"content\":\"uncommitted\"}\n\
          {\"role\":\"assistant\",\"content\":\"torn",
    );
    assert_eq!(
        f.store().last_assistant(PARENT, FIRST).unwrap().as_deref(),
        Some("committed")
    );

    write_transcript(&f.transcript(SECOND), header(SECOND, 0), b"");
    assert_eq!(f.store().last_assistant(PARENT, SECOND).unwrap(), None);
}

#[test]
fn transcript_refuses_wrong_identity_and_non_rust_versions() {
    let f = Fixture::new();
    let store = f.store();
    let mut future = header(FIRST, 1);
    future["schema_version"] = json!(2);
    for invalid in [
        json!({ "id": FIRST, "created_at": "2026-01-21T10:30:45Z" }),
        future,
        header(SECOND, 1),
    ] {
        let path = f.transcript(FIRST);
        write_transcript(
            &path,
            invalid,
            b"{\"role\":\"assistant\",\"content\":\"wrong\"}\n",
        );
        assert!(store.last_assistant(PARENT, FIRST).is_err());
        let original = fs::read(&path).unwrap();
        let mut session = Session::new_at("glm-5.3", "/child", "role", false, false, NOW).unwrap();
        session.id = FIRST.into();
        assert!(store.save_transcript(PARENT, &mut session, NOW).is_err());
        assert_eq!(fs::read(path).unwrap(), original);
    }
}

#[test]
fn invalid_ids_are_rejected_before_creating_directories() {
    let f = Fixture::new();
    let store = f.store();
    assert!(store.allocate("../wrong", NOW).is_err());
    assert!(store.last_assistant(PARENT, "../wrong").is_err());
    assert!(
        store
            .append_event(&started(FIRST, "../wrong", NOW, "invalid"))
            .is_err()
    );
    assert!(!f.paths.root().exists());
}

#[cfg(unix)]
#[test]
fn linked_artifacts_cannot_redirect_project_reads_and_writes() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let outside = f._temp.path.join("outside");
    fs::create_dir(&outside).unwrap();
    let linked_index_target = outside.join("index");
    fs::write(&linked_index_target, b"outside").unwrap();
    fs::create_dir_all(f.index().parent().unwrap()).unwrap();
    symlink(&linked_index_target, f.index()).unwrap();
    let store = f.store();
    assert!(store.list_project(&ListFilter::default()).is_err());
    assert!(
        store
            .append_event(&started(FIRST, PARENT, NOW, "blocked"))
            .is_err()
    );
    assert_eq!(fs::read(linked_index_target).unwrap(), b"outside");

    symlink(&outside, f.index().with_file_name("sessions")).unwrap();
    assert!(store.allocate(PARENT, NOW).is_err());
    assert!(store.last_assistant(PARENT, FIRST).is_err());
    assert_eq!(fs::read_dir(outside).unwrap().count(), 1);
}

#[test]
fn worktree_path_round_trips_through_jsonl_and_list_outcome() {
    let f = Fixture::new();
    let store = f.store();
    let wt = f._temp.path.join("wt-feature");
    store
        .append_event(&Event::started(
            FIRST.into(),
            NOW,
            PARENT.into(),
            2,
            "explore".into(),
            "in worktree".into(),
            Some(wt.clone()),
        ))
        .unwrap();

    let raw = fs::read_to_string(f.index()).unwrap();
    let row: Value = serde_json::from_str(raw.trim_end()).unwrap();
    assert_eq!(
        row,
        json!({
            "schema_version": 1,
            "event": "started",
            "sub_sid": FIRST,
            "ts": NOW,
            "parent_sid": PARENT,
            "parent_turn": 2,
            "type": "explore",
            "description": "in worktree",
            "worktree_path": wt.to_string_lossy(),
        })
    );

    let outcome = store.list_project(&ListFilter::default()).unwrap();
    assert_eq!(outcome.subagents.len(), 1);
    assert_eq!(outcome.subagents[0].worktree_path.as_ref(), Some(&wt));
    assert_eq!(outcome.subagents[0].parent_turn, 2);
}

#[test]
fn concurrent_threads_append_complete_events_without_corruption() {
    use std::sync::Barrier;

    let f = Fixture::new();
    let store = f.store();
    let barrier = Barrier::new(8);
    std::thread::scope(|scope| {
        for group in 0..8usize {
            let store = &store;
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                for offset in 0..10usize {
                    let sub_sid = format!("20260121-103045-{:016x}", 1000 + group * 10 + offset);
                    store
                        .append_event(&started(&sub_sid, PARENT, NOW + offset as i64, "thread"))
                        .unwrap();
                }
            });
        }
    });

    let outcome = f.store().list_project(&ListFilter::default()).unwrap();
    assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
    assert_eq!(outcome.subagents.len(), 80);
    assert_eq!(fs::read_to_string(f.index()).unwrap().lines().count(), 80);
}

#[test]
fn unversioned_and_v2_only_indexes_refuse_append_and_preserve_bytes() {
    for raw in [
        format!(
            "{{\"event\":\"started\",\"sub_sid\":\"{FIRST}\",\"ts\":\"2026-01-21T10:30:45Z\"}}\n"
        ),
        format!(
            "{{\"schema_version\":2,\"event\":\"started\",\"sub_sid\":\"{FIRST}\",\"ts\":{NOW}}}\n"
        ),
    ] {
        let f = Fixture::new();
        fs::create_dir_all(f.index().parent().unwrap()).unwrap();
        fs::write(f.index(), raw.as_bytes()).unwrap();
        let before = fs::read(f.index()).unwrap();
        assert!(
            f.store()
                .append_event(&started(SECOND, PARENT, NOW, "blocked"))
                .is_err()
        );
        assert_eq!(fs::read(f.index()).unwrap(), before);
    }
}

#[test]
fn unterminated_first_v1_tail_is_truncated_before_appending() {
    for tail in [
        "{\"schema_version\":1,\"event\":\"started\"".to_string(),
        json!({
            "schema_version": 1, "event": "started", "sub_sid": SECOND, "ts": NOW,
            "parent_sid": PARENT, "parent_turn": 0, "type": "explore", "description": "unterminated"
        })
        .to_string(),
    ] {
        let f = Fixture::new();
        fs::create_dir_all(f.index().parent().unwrap()).unwrap();
        fs::write(f.index(), tail.as_bytes()).unwrap();

        let store = f.store();
        store
            .append_event(&started(FIRST, PARENT, NOW + 1, "committed"))
            .unwrap();
        let outcome = store.list_project(&ListFilter::default()).unwrap();
        assert_eq!(outcome.subagents.len(), 1);
        assert_eq!(outcome.subagents[0].sub_sid, FIRST);
        assert_eq!(fs::read_to_string(f.index()).unwrap().lines().count(), 1);
    }
}

#[test]
fn single_condition_and_unmatched_list_filters() {
    let f = Fixture::new();
    let store = f.store();
    for event in [
        started(FIRST, PARENT, NOW, "parent-active"),
        started(SECOND, PARENT, NOW + 1, "parent-done"),
        Event::completed(SECOND.into(), NOW + 2, Tokens::default()),
        started(THIRD, OTHER_PARENT, NOW + 3, "other-done"),
        Event::completed(THIRD.into(), NOW + 4, Tokens::default()),
    ] {
        store.append_event(&event).unwrap();
    }

    let by_parent = store
        .list_project(&ListFilter {
            parent_sid: Some(PARENT.into()),
            status: None,
        })
        .unwrap();
    let by_parent_ids: Vec<_> = by_parent
        .subagents
        .iter()
        .map(|row| row.sub_sid.as_str())
        .collect();
    assert_eq!(by_parent_ids, [SECOND, FIRST]);

    let by_status = store
        .list_project(&ListFilter {
            parent_sid: None,
            status: Some(Status::Completed),
        })
        .unwrap();
    let by_status_ids: Vec<_> = by_status
        .subagents
        .iter()
        .map(|row| row.sub_sid.as_str())
        .collect();
    assert_eq!(by_status_ids, [THIRD, SECOND]);

    let empty = store
        .list_project(&ListFilter {
            parent_sid: None,
            status: Some(Status::Killed),
        })
        .unwrap();
    assert!(empty.subagents.is_empty());

    let absent_parent = store
        .list_project(&ListFilter {
            parent_sid: Some(FOURTH.into()),
            status: None,
        })
        .unwrap();
    assert!(absent_parent.subagents.is_empty());
}

#[test]
fn save_transcript_rejects_invalid_parent_and_child_ids_and_directory_target() {
    let f = Fixture::new();
    let store = f.store();

    let mut bad_child = Session::new_at("glm-5.3", "/child", "role", false, false, NOW).unwrap();
    bad_child.id = "../wrong".into();
    assert!(store.save_transcript(PARENT, &mut bad_child, NOW).is_err());

    let mut valid_child = Session::new_at("glm-5.3", "/child", "role", false, false, NOW).unwrap();
    valid_child.id = FIRST.into();
    assert!(
        store
            .save_transcript("../wrong", &mut valid_child, NOW)
            .is_err()
    );
    assert!(!f.paths.root().exists());

    // Directory at transcript.jsonl blocks both save_transcript and last_assistant.
    let sub_sid = store.allocate(PARENT, NOW).unwrap();
    let transcript_path = f.transcript(&sub_sid);
    fs::create_dir(&transcript_path).unwrap();
    let mut session = Session::new_at("glm-5.3", "/child", "role", false, false, NOW).unwrap();
    session.id = sub_sid.clone();
    assert!(store.save_transcript(PARENT, &mut session, NOW).is_err());
    assert!(transcript_path.is_dir());
    let err = store.last_assistant(PARENT, &sub_sid).unwrap_err();
    assert!(
        matches!(err, arbitrate_state::subagents::Error::Io { .. }),
        "expected Io error, got {err:?}"
    );
}

#[cfg(unix)]
#[test]
fn transcript_operations_reject_symlink_at_transcript_path() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let store = f.store();
    let sub_sid = store.allocate(PARENT, NOW).unwrap();
    let transcript_path = f.transcript(&sub_sid);
    let outside = f._temp.path.join("outside-transcript.jsonl");
    fs::write(&outside, b"outside").unwrap();
    symlink(&outside, &transcript_path).unwrap();

    let mut session = Session::new_at("glm-5.3", "/child", "role", false, false, NOW).unwrap();
    session.id = sub_sid.clone();
    assert!(store.save_transcript(PARENT, &mut session, NOW).is_err());
    assert_eq!(fs::read(&outside).unwrap(), b"outside");

    let err = store.last_assistant(PARENT, &sub_sid).unwrap_err();
    assert!(
        matches!(err, arbitrate_state::subagents::Error::Io { .. }),
        "expected Io error, got {err:?}"
    );
}
