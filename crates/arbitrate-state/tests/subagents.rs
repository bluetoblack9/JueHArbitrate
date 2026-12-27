use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use arbitrate_core::paths::Paths;
use arbitrate_core::types::{Message, ToolCall, Usage};
use arbitrate_state::session::{
    EMPTY_TOOL_CONTENT_PLACEHOLDER, Session, SessionError, SessionLockProbe, Store, load_from,
};
use arbitrate_state::subagents::{
    Error as SubagentError, Event, FollowPush, Follower, ListFilter, Status, SubagentStore, Tokens,
    apply_event,
};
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

#[test]
fn background_and_resumed_from_serialization_validation_and_folding() {
    let f = Fixture::new();
    let store = f.store();

    let plain = started(FIRST, PARENT, NOW, "plain");
    let explicit_default = started(SECOND, PARENT, NOW + 1, "explicit-default")
        .with_background(false)
        .with_resumed_from(None);
    let bg_resumed = started(THIRD, PARENT, NOW + 2, "resumed-bg")
        .with_background(true)
        .with_resumed_from(Some(FIRST.into()));

    store.append_event(&plain).unwrap();
    store.append_event(&explicit_default).unwrap();
    store.append_event(&bg_resumed).unwrap();

    // Rejection cases for resumed_from
    for bad_from in ["", "../invalid", FOURTH] {
        let bad =
            started(FOURTH, PARENT, NOW + 3, "bad-resume").with_resumed_from(Some(bad_from.into()));
        assert!(
            store.append_event(&bad).is_err(),
            "resumed_from={bad_from:?} must be rejected"
        );
    }

    let lines: Vec<Value> = fs::read_to_string(f.index())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);

    // background: false and resumed_from: None must be omitted on serialization
    for obj in [&lines[0], &lines[1]] {
        let map = obj.as_object().unwrap();
        assert!(!map.contains_key("background"), "{obj}");
        assert!(!map.contains_key("resumed_from"), "{obj}");
    }
    assert_eq!(lines[2]["background"], json!(true));
    assert_eq!(lines[2]["resumed_from"], json!(FIRST));

    let outcome = store.list_project(&ListFilter::default()).unwrap();
    assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
    assert_eq!(outcome.subagents.len(), 3);
    // Sorted by started_at descending: THIRD, SECOND, FIRST
    assert_eq!(outcome.subagents[0].sub_sid, THIRD);
    assert!(outcome.subagents[0].background);
    assert_eq!(outcome.subagents[0].resumed_from.as_deref(), Some(FIRST));
    assert!(!outcome.subagents[0].notified);

    assert_eq!(outcome.subagents[1].sub_sid, SECOND);
    assert!(!outcome.subagents[1].background);
    assert_eq!(outcome.subagents[1].resumed_from, None);
    assert!(!outcome.subagents[1].notified);

    assert_eq!(outcome.subagents[2].sub_sid, FIRST);
    assert!(!outcome.subagents[2].background);
    assert_eq!(outcome.subagents[2].resumed_from, None);
}

#[test]
fn notified_event_marks_delivery_in_active_and_terminal_states_without_mutating_status_or_parent_turn()
 {
    let f = Fixture::new();
    let store = f.store();
    let tokens = Tokens {
        prompt: 10,
        completion: 5,
        cache_hit: 4,
    };
    let start_with_turn = |sub_sid: &str, ts: i64, parent_turn: u64| {
        Event::started(
            sub_sid.into(),
            ts,
            PARENT.into(),
            parent_turn,
            "explore".into(),
            "task".into(),
            None,
        )
        .with_background(true)
    };

    store.append_event(&start_with_turn(FIRST, NOW, 3)).unwrap();
    store
        .append_event(&start_with_turn(SECOND, NOW + 1, 4))
        .unwrap();
    store
        .append_event(&start_with_turn(THIRD, NOW + 2, 5))
        .unwrap();
    store
        .append_event(&start_with_turn(FOURTH, NOW + 3, 6))
        .unwrap();

    // 1. Notified while Active, then Completed -> notified stays true, status/ended_at follow Completed
    store
        .append_event(&Event::notified(FIRST.into(), NOW + 10))
        .unwrap();
    let mid = store.list_project(&ListFilter::default()).unwrap();
    let first_mid = mid.subagents.iter().find(|r| r.sub_sid == FIRST).unwrap();
    assert!(first_mid.notified);
    assert_eq!(first_mid.status, Status::Active);
    assert_eq!(first_mid.ended_at, None);
    assert_eq!(first_mid.parent_turn, 3);

    store
        .append_event(&Event::completed(FIRST.into(), NOW + 11, tokens))
        .unwrap();

    // 2. Completed -> Notified
    store
        .append_event(&Event::completed(SECOND.into(), NOW + 12, tokens))
        .unwrap();
    store
        .append_event(&Event::notified(SECOND.into(), NOW + 13))
        .unwrap();

    // 3. Failed -> Notified
    store
        .append_event(&Event::failed(THIRD.into(), NOW + 14, "boom".into()))
        .unwrap();
    store
        .append_event(&Event::notified(THIRD.into(), NOW + 15))
        .unwrap();

    // 4. Orphaned -> v1 notified line carrying extra "parent_turn": 9
    store
        .append_event(&Event::orphaned(FOURTH.into(), NOW + 16))
        .unwrap();
    append_raw(
        &f.index(),
        format!(
            "{{\"schema_version\":1,\"event\":\"notified\",\"sub_sid\":\"{FOURTH}\",\"ts\":{},\"parent_turn\":9}}\n",
            NOW + 17
        )
        .as_bytes(),
    );

    let outcome = store.list_project(&ListFilter::default()).unwrap();
    assert!(outcome.diagnostics.is_empty(), "{:?}", outcome.diagnostics);
    let by_id = |id: &str| outcome.subagents.iter().find(|r| r.sub_sid == id).unwrap();

    let r1 = by_id(FIRST);
    assert_eq!(r1.status, Status::Completed);
    assert_eq!(r1.ended_at, Some(NOW + 11));
    assert_eq!(r1.parent_turn, 3);
    assert!(r1.notified);

    let r2 = by_id(SECOND);
    assert_eq!(r2.status, Status::Completed);
    assert_eq!(r2.ended_at, Some(NOW + 12));
    assert_eq!(r2.parent_turn, 4);
    assert!(r2.notified);

    let r3 = by_id(THIRD);
    assert_eq!(r3.status, Status::Failed);
    assert_eq!(r3.ended_at, Some(NOW + 14));
    assert_eq!(r3.parent_turn, 5);
    assert!(r3.notified);

    let r4 = by_id(FOURTH);
    assert_eq!(r4.status, Status::Orphaned);
    assert_eq!(r4.ended_at, Some(NOW + 16));
    assert_eq!(r4.parent_turn, 6);
    assert!(r4.notified);

    // Direct apply_event contract: Notified returns Ok(false) and extra parent_turn deserializes cleanly
    let mut map = std::collections::HashMap::new();
    assert!(apply_event(&mut map, start_with_turn(FIRST, NOW, 7)).unwrap());
    let raw_notified: Event = serde_json::from_str(&format!(
        "{{\"schema_version\":1,\"event\":\"notified\",\"sub_sid\":\"{FIRST}\",\"ts\":{},\"parent_turn\":9}}",
        NOW + 1
    ))
    .unwrap();
    assert!(!apply_event(&mut map, raw_notified).unwrap());
    assert!(map[FIRST].notified);
    assert_eq!(map[FIRST].parent_turn, 7);
    assert_eq!(map[FIRST].status, Status::Active);
}

#[test]
fn completed_to_promoted_preserves_tokens_while_other_terminal_conflicts_produce_diagnostics() {
    let f = Fixture::new();
    let store = f.store();
    let tokens = Tokens {
        prompt: 42,
        completion: 17,
        cache_hit: 30,
    };

    for sid in [FIRST, SECOND, THIRD, FOURTH] {
        store
            .append_event(&started(sid, PARENT, NOW, "item"))
            .unwrap();
    }

    // Completed -> Promoted is allowed and preserves tokens
    store
        .append_event(&Event::completed(FIRST.into(), NOW + 1, tokens))
        .unwrap();
    store
        .append_event(&Event::promoted(FIRST.into(), NOW + 2))
        .unwrap();

    // Completed -> Failed is rejected with diagnostic
    store
        .append_event(&Event::completed(SECOND.into(), NOW + 1, tokens))
        .unwrap();
    store
        .append_event(&Event::failed(SECOND.into(), NOW + 2, "late error".into()))
        .unwrap();

    // Orphaned -> Completed is rejected with diagnostic
    store
        .append_event(&Event::orphaned(THIRD.into(), NOW + 1))
        .unwrap();
    store
        .append_event(&Event::completed(THIRD.into(), NOW + 2, tokens))
        .unwrap();

    // Failed -> Promoted is rejected with diagnostic
    store
        .append_event(&Event::failed(FOURTH.into(), NOW + 1, "boom".into()))
        .unwrap();
    store
        .append_event(&Event::promoted(FOURTH.into(), NOW + 2))
        .unwrap();

    let outcome = store.list_project(&ListFilter::default()).unwrap();
    assert_eq!(outcome.diagnostics.len(), 3, "{:?}", outcome.diagnostics);
    let by_id = |id: &str| outcome.subagents.iter().find(|r| r.sub_sid == id).unwrap();

    let r1 = by_id(FIRST);
    assert_eq!(r1.status, Status::Promoted);
    assert_eq!(r1.ended_at, Some(NOW + 2));
    assert_eq!(r1.tokens, Some(tokens));

    let r2 = by_id(SECOND);
    assert_eq!(r2.status, Status::Completed);
    assert_eq!(r2.tokens, Some(tokens));
    assert_eq!(r2.reason, None);

    let r3 = by_id(THIRD);
    assert_eq!(r3.status, Status::Orphaned);
    assert_eq!(r3.tokens, None);

    let r4 = by_id(FOURTH);
    assert_eq!(r4.status, Status::Failed);
    assert_eq!(r4.reason.as_deref(), Some("boom"));
}

#[test]
fn concurrent_reconciliation_appends_one_orphaned_event() {
    let f = Fixture::new();
    let store = f.store();
    store
        .append_event(&started(FIRST, OTHER_PARENT, NOW, "background"))
        .unwrap();

    let (first_probe, wait_first_probe) = std::sync::mpsc::channel();
    let (second_probe, wait_second_probe) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let other_store = store.clone();
        let other = scope.spawn(move || {
            other_store
                .reconcile_orphans(
                    Some(PARENT),
                    |_| {
                        first_probe.send(()).unwrap();
                        wait_second_probe
                            .recv_timeout(Duration::from_secs(5))
                            .unwrap();
                        SessionLockProbe::Inactive
                    },
                    NOW + 1,
                )
                .unwrap()
        });
        let this = store
            .reconcile_orphans(
                None,
                |_| {
                    wait_first_probe
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                    second_probe.send(()).unwrap();
                    SessionLockProbe::Inactive
                },
                NOW + 2,
            )
            .unwrap();
        assert_eq!(
            this.orphaned.len() + other.join().unwrap().orphaned.len(),
            1
        );
    });

    let list = store.list_project(&ListFilter::default()).unwrap();
    assert_eq!(list.subagents[0].status, Status::Orphaned);
    assert!(list.diagnostics.is_empty(), "{:?}", list.diagnostics);
}

#[test]
fn reconciliation_times_out_when_project_index_lock_is_held() {
    let f = Fixture::new();
    let store = f.store();
    store
        .append_event(&started(FIRST, PARENT, NOW, "background"))
        .unwrap();
    let lock_path = f.index().with_file_name("subagents.jsonl.lock");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    lock.lock().unwrap();

    let (send_result, receive_result) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let result = store.reconcile_orphans(Some(PARENT), |_| unreachable!(), NOW + 1);
        send_result.send(result).unwrap();
    });
    let observed = receive_result.recv_timeout(Duration::from_secs(5));
    drop(lock);
    worker.join().unwrap();

    let error = observed
        .expect("orphan reconciliation must return while the lock is held")
        .unwrap_err();
    match error {
        SubagentError::Io { path, source } => {
            assert_eq!(
                path.canonicalize().unwrap(),
                lock_path.canonicalize().unwrap()
            );
            assert_eq!(source.kind(), std::io::ErrorKind::TimedOut);
        }
        other => panic!("expected a lock timeout, got {other}"),
    }
    let list = f.store().list_project(&ListFilter::default()).unwrap();
    assert_eq!(list.subagents[0].status, Status::Active);
}

#[test]
fn probe_session_lock_and_reconcile_orphans_respect_d08_liveness_and_never_create_locks() {
    let f = Fixture::new();
    let store = f.store();
    let sessions_dir = f._temp.path.join("sessions");
    let session_store = Store::at(&sessions_dir).unwrap();

    // Missing index creates nothing
    let empty_outcome = store
        .reconcile_orphans(Some(PARENT), |id| session_store.probe_session_lock(id), NOW)
        .unwrap();
    assert!(empty_outcome.orphaned.is_empty());
    assert!(empty_outcome.diagnostics.is_empty());
    assert!(!f.paths.root().exists());
    assert!(!sessions_dir.exists());

    // Create own parent and other parent sessions holding D08 locks
    let mut own_session = Session::new_at("glm-5.3", "/p", "", false, false, NOW).unwrap();
    own_session.id = PARENT.into();
    let _own_writer = session_store.create(own_session).unwrap();

    let mut other_session = Session::new_at("glm-5.3", "/p", "", false, false, NOW).unwrap();
    other_session.id = OTHER_PARENT.into();
    let other_writer = session_store.create(other_session).unwrap();

    // Missing lock file -> Inactive without creating <id>.lock
    assert!(matches!(
        session_store.probe_session_lock(THIRD),
        SessionLockProbe::Inactive
    ));
    assert!(!sessions_dir.join(format!("{THIRD}.lock")).exists());

    // Alive lock held by SessionWriter
    assert!(matches!(
        session_store.probe_session_lock(OTHER_PARENT),
        SessionLockProbe::Alive
    ));

    // Invalid ID -> Error(InvalidInput)
    match session_store.probe_session_lock("../bad") {
        SessionLockProbe::Error(err) => {
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        }
        other => panic!("expected Error for invalid id, got {other:?}"),
    }

    // Directory at <id>.lock -> Error
    let dir_lock_path = sessions_dir.join(format!("{FOURTH}.lock"));
    fs::create_dir(&dir_lock_path).unwrap();
    assert!(matches!(
        session_store.probe_session_lock(FOURTH),
        SessionLockProbe::Error(_)
    ));

    // Subagents across own parent, alive other parent (2 rows to test cache), missing lock, dir-lock, and completed
    let s_own = "20260121-103045-00000000000000a1";
    let s_other_1 = "20260121-103045-00000000000000a2";
    let s_other_2 = "20260121-103045-00000000000000a3";
    let s_missing_lock = "20260121-103045-00000000000000a4";
    let s_err_lock = "20260121-103045-00000000000000a5";
    let s_completed = "20260121-103045-00000000000000a6";

    for ev in [
        started(s_own, PARENT, NOW, "own"),
        started(s_other_1, OTHER_PARENT, NOW, "other1"),
        started(s_other_2, OTHER_PARENT, NOW, "other2"),
        started(s_missing_lock, THIRD, NOW, "missing-lock"),
        started(s_err_lock, FOURTH, NOW, "err-lock"),
        started(s_completed, THIRD, NOW, "already-done"),
        Event::completed(s_completed.into(), NOW + 1, Tokens::default()),
    ] {
        store.append_event(&ev).unwrap();
    }

    let mut probed_ids = Vec::new();
    let outcome1 = store
        .reconcile_orphans(
            Some(PARENT),
            |id| {
                probed_ids.push(id.to_owned());
                session_store.probe_session_lock(id)
            },
            NOW + 10,
        )
        .unwrap();

    // own_parent_sid must NOT be probed; OTHER_PARENT probed once despite 2 rows
    assert!(!probed_ids.contains(&PARENT.to_string()));
    assert_eq!(
        probed_ids.iter().filter(|id| *id == OTHER_PARENT).count(),
        1
    );

    assert_eq!(outcome1.orphaned.len(), 2);
    assert!(outcome1.orphaned.contains(&s_own.to_string()));
    assert!(outcome1.orphaned.contains(&s_missing_lock.to_string()));
    assert_eq!(outcome1.diagnostics.len(), 1);
    assert!(
        outcome1.diagnostics[0].contains(FOURTH),
        "{:?}",
        outcome1.diagnostics
    );
    assert!(!sessions_dir.join(format!("{THIRD}.lock")).exists());
    assert!(dir_lock_path.is_dir());

    // Idempotent repeat call
    let outcome2 = store
        .reconcile_orphans(
            Some(PARENT),
            |id| session_store.probe_session_lock(id),
            NOW + 11,
        )
        .unwrap();
    assert!(outcome2.orphaned.is_empty());

    // Transfer lock via SessionWriter::into_lock() -> still Alive!
    let retained_lock = other_writer.into_lock();
    assert!(matches!(
        session_store.probe_session_lock(OTHER_PARENT),
        SessionLockProbe::Alive
    ));
    let outcome3 = store
        .reconcile_orphans(
            Some(PARENT),
            |id| session_store.probe_session_lock(id),
            NOW + 12,
        )
        .unwrap();
    assert!(outcome3.orphaned.is_empty());

    // Drop retained SessionLock -> now Inactive and both OTHER_PARENT rows are orphaned
    drop(retained_lock);
    assert!(matches!(
        session_store.probe_session_lock(OTHER_PARENT),
        SessionLockProbe::Inactive
    ));
    let outcome4 = store
        .reconcile_orphans(
            Some(PARENT),
            |id| session_store.probe_session_lock(id),
            NOW + 13,
        )
        .unwrap();
    assert_eq!(outcome4.orphaned.len(), 2);
    assert!(outcome4.orphaned.contains(&s_other_1.to_string()));
    assert!(outcome4.orphaned.contains(&s_other_2.to_string()));

    // Final statuses check
    let listed = store.list_project(&ListFilter::default()).unwrap();
    let status_of = |id: &str| {
        listed
            .subagents
            .iter()
            .find(|r| r.sub_sid == id)
            .unwrap()
            .status
    };
    assert_eq!(status_of(s_own), Status::Orphaned);
    assert_eq!(status_of(s_missing_lock), Status::Orphaned);
    assert_eq!(status_of(s_other_1), Status::Orphaned);
    assert_eq!(status_of(s_other_2), Status::Orphaned);
    assert_eq!(status_of(s_err_lock), Status::Active);
    assert_eq!(status_of(s_completed), Status::Completed);
}

#[cfg(unix)]
#[test]
fn probe_session_lock_and_reconcile_orphans_reject_symlink_lock_conservatively() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let store = f.store();
    let sessions_dir = f._temp.path.join("sessions");
    let session_store = Store::at(&sessions_dir).unwrap();
    session_store.ensure_dir().unwrap();

    let outside_lock = f._temp.path.join("outside.lock");
    fs::write(&outside_lock, b"").unwrap();
    symlink(
        &outside_lock,
        sessions_dir.join(format!("{OTHER_PARENT}.lock")),
    )
    .unwrap();

    assert!(matches!(
        session_store.probe_session_lock(OTHER_PARENT),
        SessionLockProbe::Error(_)
    ));

    store
        .append_event(&started(FIRST, OTHER_PARENT, NOW, "symlinked-parent-lock"))
        .unwrap();
    let outcome = store
        .reconcile_orphans(
            Some(PARENT),
            |id| session_store.probe_session_lock(id),
            NOW + 5,
        )
        .unwrap();
    assert!(outcome.orphaned.is_empty());
    assert_eq!(outcome.diagnostics.len(), 1);
    assert!(outcome.diagnostics[0].contains(OTHER_PARENT));

    let listed = store.list_project(&ListFilter::default()).unwrap();
    assert_eq!(listed.subagents[0].status, Status::Active);
}

#[test]
fn load_transcript_strictly_validates_and_repairs_in_memory_without_modifying_disk() {
    let f = Fixture::new();
    let store = f.store();

    // Invalid IDs rejected
    assert!(store.load_transcript("../bad", FIRST).is_err());
    assert!(store.load_transcript(PARENT, "../bad").is_err());

    // Header-only empty history -> Ok with empty messages
    write_transcript(&f.transcript(FIRST), header(FIRST, 0), b"");
    let empty_sess = store.load_transcript(PARENT, FIRST).unwrap();
    assert_eq!(empty_sess.id, FIRST);
    assert!(empty_sess.messages.is_empty());

    // Non-v1 header, SID mismatch, corrupt committed prefix, out-of-bounds committed count
    let mut v2 = header(SECOND, 0);
    v2["schema_version"] = json!(2);
    write_transcript(&f.transcript(SECOND), v2, b"");
    assert!(matches!(
        store.load_transcript(PARENT, SECOND),
        Err(SubagentError::Session(
            SessionError::UnsupportedSchemaVersion { found: 2 }
        ))
    ));

    write_transcript(&f.transcript(SECOND), header(FIRST, 0), b"");
    assert!(matches!(
        store.load_transcript(PARENT, SECOND),
        Err(SubagentError::Session(
            SessionError::HeaderIdMismatch { .. }
        ))
    ));

    write_transcript(&f.transcript(SECOND), header(SECOND, 1), b"{corrupt\n");
    assert!(matches!(
        store.load_transcript(PARENT, SECOND),
        Err(SubagentError::Session(SessionError::InvalidMessage { .. }))
    ));

    write_transcript(
        &f.transcript(SECOND),
        header(SECOND, 2),
        b"{\"role\":\"user\",\"content\":\"hi\"}\n",
    );
    assert!(matches!(
        store.load_transcript(PARENT, SECOND),
        Err(SubagentError::Session(
            SessionError::CommittedCountOutOfBounds { .. }
        ))
    ));

    // Corrupt tail -> CorruptTail error
    write_transcript(
        &f.transcript(THIRD),
        header(THIRD, 1),
        b"{\"role\":\"user\",\"content\":\"hi\"}\n{corrupt_tail\n",
    );
    assert!(matches!(
        store.load_transcript(PARENT, THIRD),
        Err(SubagentError::Session(SessionError::CorruptTail { .. }))
    ));

    // Repair in memory (empty tool content + trailing unpaired tool_calls) without touching disk bytes
    let repair_path = f.transcript(FOURTH);
    let messages_payload = concat!(
        "{\"role\":\"user\",\"content\":\"run tool\"}\n",
        "{\"role\":\"assistant\",\"tool_calls\":[{\"id\":\"call_1\",\"name\":\"read\",\"arguments\":\"{}\"}]}\n",
        "{\"role\":\"tool\",\"tool_call_id\":\"call_1\",\"content\":\"\"}\n",
        "{\"role\":\"assistant\",\"tool_calls\":[{\"id\":\"call_2\",\"name\":\"grep\",\"arguments\":\"{}\"}]}\n",
    );
    write_transcript(&repair_path, header(FOURTH, 4), messages_payload.as_bytes());
    let disk_before = fs::read(&repair_path).unwrap();

    let repaired = store.load_transcript(PARENT, FOURTH).unwrap();
    assert_eq!(repaired.messages.len(), 3);
    assert_eq!(repaired.committed_message_count, 3);
    assert_eq!(repaired.messages[2].role, "tool");
    assert_eq!(repaired.messages[2].content, EMPTY_TOOL_CONTENT_PLACEHOLDER);
    assert_eq!(
        repaired.messages[1].tool_calls,
        vec![ToolCall {
            index: None,
            id: "call_1".into(),
            kind: String::new(),
            name: "read".into(),
            arguments: "{}".into(),
        }]
    );
    assert_eq!(fs::read(&repair_path).unwrap(), disk_before);
}

#[cfg(unix)]
#[test]
fn load_transcript_rejects_symlink_file_and_directory() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let store = f.store();

    // Symlinked transcript.jsonl
    let sub1 = store.allocate(PARENT, NOW).unwrap();
    let outside_file = f._temp.path.join("outside-transcript.jsonl");
    fs::write(&outside_file, format!("{}\n", header(&sub1, 0))).unwrap();
    symlink(&outside_file, f.transcript(&sub1)).unwrap();
    assert!(matches!(
        store.load_transcript(PARENT, &sub1),
        Err(SubagentError::Io { .. })
    ));

    // Symlinked sub_sid directory
    let outside_dir = f._temp.path.join("outside-dir");
    fs::create_dir(&outside_dir).unwrap();
    fs::write(
        outside_dir.join("transcript.jsonl"),
        format!("{}\n", header(SECOND, 0)),
    )
    .unwrap();
    let child_dir = f
        .paths
        .subagent_session_dir(&f.project, PARENT, SECOND)
        .unwrap();
    symlink(&outside_dir, &child_dir).unwrap();
    assert!(matches!(
        store.load_transcript(PARENT, SECOND),
        Err(SubagentError::Io { .. })
    ));
}

#[test]
fn follower_anchors_at_end_and_tracks_preexisting_active_to_terminal() {
    let f = Fixture::new();
    let store = f.store();
    let tokens = Tokens {
        prompt: 11,
        completion: 7,
        cache_hit: 3,
    };

    store
        .append_event(&started(FIRST, PARENT, NOW, "already-done"))
        .unwrap();
    store
        .append_event(&Event::completed(FIRST.into(), NOW + 1, tokens))
        .unwrap();
    store
        .append_event(&started(SECOND, PARENT, NOW + 2, "preexisting-active"))
        .unwrap();

    let mut follower = Follower::new(f.index());
    assert!(follower.poll().is_empty());

    store
        .append_event(&started(THIRD, PARENT, NOW + 3, "new-run").with_background(true))
        .unwrap();
    let p1 = follower.poll();
    assert_eq!(p1.len(), 1);
    assert_eq!(p1[0].event, "started");
    assert_eq!(p1[0].subagent.sub_sid, THIRD);
    assert_eq!(p1[0].subagent.status, Status::Active);
    assert!(p1[0].subagent.background);

    // Pre-existing Active row completes -> must emit push!
    store
        .append_event(&Event::completed(SECOND.into(), NOW + 4, tokens))
        .unwrap();
    let p2 = follower.poll();
    assert_eq!(p2.len(), 1);
    assert_eq!(p2[0].event, "completed");
    assert_eq!(p2[0].subagent.sub_sid, SECOND);
    assert_eq!(p2[0].subagent.status, Status::Completed);
    assert_eq!(p2[0].subagent.tokens, Some(tokens));

    store
        .append_event(&Event::completed(THIRD.into(), NOW + 5, tokens))
        .unwrap();
    let p3 = follower.poll();
    assert_eq!(p3.len(), 1);
    assert_eq!(p3[0].event, "completed");
    assert_eq!(p3[0].subagent.sub_sid, THIRD);
}

#[test]
fn follower_new_with_trailing_partial_line_does_not_skip_it() {
    let f = Fixture::new();
    let store = f.store();
    store
        .append_event(&started(FIRST, PARENT, NOW, "complete"))
        .unwrap();
    let partial = serde_json::to_string(&started(SECOND, PARENT, NOW + 1, "partial")).unwrap();
    append_raw(&f.index(), partial.as_bytes());

    let mut follower = Follower::new(f.index());
    assert!(follower.poll().is_empty());

    append_raw(&f.index(), b"\n");
    let pushes = follower.poll();
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0].event, "started");
    assert_eq!(pushes[0].subagent.sub_sid, SECOND);
}

#[test]
fn follower_missing_index_then_created() {
    let f = Fixture::new();
    let mut follower = Follower::new(f.index());
    assert!(follower.poll().is_empty());
    assert!(!f.index().exists());

    let store = f.store();
    store
        .append_event(&started(FIRST, PARENT, NOW, "created-later"))
        .unwrap();
    store
        .append_event(&Event::completed(FIRST.into(), NOW + 1, Tokens::default()))
        .unwrap();

    let pushes = follower.poll();
    assert_eq!(pushes.len(), 2);
    assert_eq!(pushes[0].event, "started");
    assert_eq!(pushes[0].subagent.sub_sid, FIRST);
    assert_eq!(pushes[0].subagent.status, Status::Active);
    assert_eq!(pushes[1].event, "completed");
    assert_eq!(pushes[1].subagent.sub_sid, FIRST);
    assert_eq!(pushes[1].subagent.status, Status::Completed);
    assert!(follower.poll().is_empty());
}

#[test]
fn follower_poll_leaves_partial_line_for_next_poll() {
    let f = Fixture::new();
    let store = f.store();
    store
        .append_event(&started(FIRST, PARENT, NOW, "initial"))
        .unwrap();
    let mut follower = Follower::new(f.index());

    let line1 = format!(
        "{}\n",
        serde_json::to_string(&started(SECOND, PARENT, NOW + 1, "complete")).unwrap()
    );
    let line2_partial = serde_json::to_string(&started(THIRD, PARENT, NOW + 2, "half")).unwrap();
    append_raw(&f.index(), line1.as_bytes());
    append_raw(&f.index(), line2_partial.as_bytes());

    let p1 = follower.poll();
    assert_eq!(p1.len(), 1);
    assert_eq!(p1[0].subagent.sub_sid, SECOND);
    assert!(follower.poll().is_empty());

    append_raw(&f.index(), b"\n");
    let p2 = follower.poll();
    assert_eq!(p2.len(), 1);
    assert_eq!(p2[0].event, "started");
    assert_eq!(p2[0].subagent.sub_sid, THIRD);
}

#[test]
fn follower_ignores_non_panel_kinds_duplicates_unstarted_terminals_and_non_v1() {
    let f = Fixture::new();
    let store = f.store();
    store
        .append_event(&started(FIRST, PARENT, NOW, "seed"))
        .unwrap();
    let mut follower = Follower::new(f.index());

    let tokens = Tokens {
        prompt: 5,
        completion: 2,
        cache_hit: 1,
    };
    let mut raw = String::new();
    // Terminal without prior started
    raw.push_str(&serde_json::to_string(&Event::killed(FOURTH.into(), NOW + 1)).unwrap());
    raw.push('\n');
    // Valid new started
    raw.push_str(&serde_json::to_string(&started(SECOND, PARENT, NOW + 2, "valid")).unwrap());
    raw.push('\n');
    // Duplicate started
    raw.push_str(&serde_json::to_string(&started(SECOND, PARENT, NOW + 3, "dup")).unwrap());
    raw.push('\n');
    // Notified while Active
    raw.push_str(&serde_json::to_string(&Event::notified(SECOND.into(), NOW + 4)).unwrap());
    raw.push('\n');
    // Non-v1, missing schema_version, invalid JSON, blank line, unknown v1 event
    raw.push_str(&format!(
        "{{\"schema_version\":2,\"event\":\"killed\",\"sub_sid\":\"{SECOND}\",\"ts\":{}}}\n",
        NOW + 5
    ));
    raw.push_str(&format!(
        "{{\"event\":\"started\",\"sub_sid\":\"{THIRD}\",\"ts\":{}}}\n",
        NOW + 5
    ));
    raw.push_str("{broken\n\n");
    raw.push_str(&format!(
        "{{\"schema_version\":1,\"event\":\"future_kind\",\"sub_sid\":\"{SECOND}\",\"ts\":{}}}\n",
        NOW + 5
    ));
    // Valid Completed + Notified + Completed->Promoted + conflicting Failed
    raw.push_str(
        &serde_json::to_string(&Event::completed(SECOND.into(), NOW + 6, tokens)).unwrap(),
    );
    raw.push('\n');
    raw.push_str(&serde_json::to_string(&Event::notified(SECOND.into(), NOW + 7)).unwrap());
    raw.push('\n');
    raw.push_str(&serde_json::to_string(&Event::promoted(SECOND.into(), NOW + 8)).unwrap());
    raw.push('\n');
    raw.push_str(
        &serde_json::to_string(&Event::failed(SECOND.into(), NOW + 9, "late".into())).unwrap(),
    );
    raw.push('\n');
    append_raw(&f.index(), raw.as_bytes());

    let pushes: Vec<FollowPush> = follower.poll();
    let summary: Vec<(&str, &str, Status)> = pushes
        .iter()
        .map(|p| {
            (
                p.event.as_str(),
                p.subagent.sub_sid.as_str(),
                p.subagent.status,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("started", SECOND, Status::Active),
            ("completed", SECOND, Status::Completed),
            ("promoted", SECOND, Status::Promoted),
        ]
    );
    assert_eq!(pushes[2].subagent.tokens, Some(tokens));
    assert!(pushes[2].subagent.notified);
}

#[test]
fn follower_truncation_refolds_from_start() {
    let f = Fixture::new();
    let store = f.store();
    for ev in [
        started(FIRST, PARENT, NOW, "first-long-description"),
        Event::completed(FIRST.into(), NOW + 1, Tokens::default()),
        started(SECOND, PARENT, NOW + 2, "second-long-description"),
    ] {
        store.append_event(&ev).unwrap();
    }
    let mut follower = Follower::new(f.index());
    assert!(follower.poll().is_empty());

    // Rewrite index to a shorter length than current offset
    let replacement = format!(
        "{}\n",
        serde_json::to_string(&started(THIRD, PARENT, NOW + 3, "short")).unwrap()
    );
    fs::write(f.index(), replacement.as_bytes()).unwrap();

    let p1 = follower.poll();
    assert_eq!(p1.len(), 1);
    assert_eq!(p1[0].event, "started");
    assert_eq!(p1[0].subagent.sub_sid, THIRD);

    store
        .append_event(&Event::completed(THIRD.into(), NOW + 4, Tokens::default()))
        .unwrap();
    let p2 = follower.poll();
    assert_eq!(p2.len(), 1);
    assert_eq!(p2[0].event, "completed");
    assert_eq!(p2[0].subagent.sub_sid, THIRD);
}

#[cfg(unix)]
#[test]
fn follower_rejects_symlink_index_without_mutating_offset() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let store = f.store();
    store
        .append_event(&started(FIRST, PARENT, NOW, "anchor"))
        .unwrap();
    let mut follower = Follower::new(f.index());
    assert!(follower.poll().is_empty());

    let backup = f._temp.path.join("index.bak");
    fs::rename(f.index(), &backup).unwrap();

    let outside = f._temp.path.join("outside-index.jsonl");
    let bait = format!(
        "{}\n{}\n",
        serde_json::to_string(&started(SECOND, PARENT, NOW + 1, "bait-1")).unwrap(),
        serde_json::to_string(&started(THIRD, PARENT, NOW + 2, "bait-2")).unwrap(),
    );
    fs::write(&outside, bait.as_bytes()).unwrap();
    symlink(&outside, f.index()).unwrap();

    // Symlinked index is refused and offset is preserved
    assert!(follower.poll().is_empty());

    // Restore original regular index and append one event -> only that event is pushed
    fs::remove_file(f.index()).unwrap();
    fs::rename(&backup, f.index()).unwrap();
    store
        .append_event(&Event::completed(FIRST.into(), NOW + 3, Tokens::default()))
        .unwrap();

    let pushes = follower.poll();
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0].event, "completed");
    assert_eq!(pushes[0].subagent.sub_sid, FIRST);
}

const LOCK_HOLD_DIR: &str = "ARBITRATE_TEST_SESSION_LOCK_DIR";
const LOCK_HOLD_ID: &str = "ARBITRATE_TEST_SESSION_LOCK_ID";
const LOCK_HOLD_READY: &str = "ARBITRATE_TEST_SESSION_LOCK_READY";
const LOCK_HOLD_STOP: &str = "ARBITRATE_TEST_SESSION_LOCK_STOP";

#[test]
fn session_lock_holder_helper() {
    let Some(dir) = std::env::var_os(LOCK_HOLD_DIR) else {
        return;
    };
    let id = std::env::var(LOCK_HOLD_ID).unwrap();
    let ready = PathBuf::from(std::env::var_os(LOCK_HOLD_READY).unwrap());
    let stop = PathBuf::from(std::env::var_os(LOCK_HOLD_STOP).unwrap());
    let store = Store::at(PathBuf::from(dir)).unwrap();
    let mut sess = Session::new_at("glm-5.3", "/p", "", false, false, NOW).unwrap();
    sess.id = id;
    let _writer = store.create(sess).unwrap();
    fs::write(&ready, b"ready").unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !stop.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn probe_session_lock_and_reconcile_orphans_respect_cross_process_d08_lock() {
    let f = Fixture::new();
    let store = f.store();
    let sessions_dir = f._temp.path.join("sessions-xproc");
    let session_store = Store::at(&sessions_dir).unwrap();
    let ready = f._temp.path.join("holder.ready");
    let stop = f._temp.path.join("holder.stop");

    let mut holder = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "session_lock_holder_helper", "--quiet"])
        .env(LOCK_HOLD_DIR, &sessions_dir)
        .env(LOCK_HOLD_ID, OTHER_PARENT)
        .env(LOCK_HOLD_READY, &ready)
        .env(LOCK_HOLD_STOP, &stop)
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        assert!(
            Instant::now() < deadline,
            "lock holder helper did not become ready"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    store
        .append_event(&started(FIRST, OTHER_PARENT, NOW, "xproc-alive"))
        .unwrap();
    assert!(matches!(
        session_store.probe_session_lock(OTHER_PARENT),
        SessionLockProbe::Alive
    ));
    let out_alive = store
        .reconcile_orphans(
            Some(PARENT),
            |id| session_store.probe_session_lock(id),
            NOW + 5,
        )
        .unwrap();
    assert!(out_alive.orphaned.is_empty());

    fs::write(&stop, b"stop").unwrap();
    let status = holder.wait().unwrap();
    assert!(status.success(), "{status}");

    assert!(matches!(
        session_store.probe_session_lock(OTHER_PARENT),
        SessionLockProbe::Inactive
    ));
    let out_dead = store
        .reconcile_orphans(
            Some(PARENT),
            |id| session_store.probe_session_lock(id),
            NOW + 6,
        )
        .unwrap();
    assert_eq!(out_dead.orphaned, vec![FIRST.to_string()]);
}

#[test]
fn probe_lock_load_transcript_and_follower_reject_hardlinks_and_invalid_resumed_from_on_disk() {
    let f = Fixture::new();
    let store = f.store();
    let sessions_dir = f._temp.path.join("sessions-hl");
    let session_store = Store::at(&sessions_dir).unwrap();
    session_store.ensure_dir().unwrap();

    // 1. Multi-hardlink lock file -> Error
    let lock_path = sessions_dir.join(format!("{OTHER_PARENT}.lock"));
    fs::write(&lock_path, b"").unwrap();
    let lock_alias = f._temp.path.join("lock-alias");
    fs::hard_link(&lock_path, &lock_alias).unwrap();
    assert!(matches!(
        session_store.probe_session_lock(OTHER_PARENT),
        SessionLockProbe::Error(_)
    ));

    // 2. Multi-hardlink transcript.jsonl -> Error
    write_transcript(&f.transcript(FIRST), header(FIRST, 0), b"");
    let tx_alias = f._temp.path.join("tx-alias");
    fs::hard_link(f.transcript(FIRST), &tx_alias).unwrap();
    assert!(matches!(
        store.load_transcript(PARENT, FIRST),
        Err(SubagentError::Io { .. })
    ));

    // 3. Invalid resumed_from lines on disk (empty, bad id, self-ref) are skipped by list_project & Follower
    store
        .append_event(&started(FIRST, PARENT, NOW, "valid"))
        .unwrap();
    let mut follower = Follower::new(f.index());
    for bad_from in ["", "../escape", SECOND] {
        let line = json!({
            "schema_version": 1,
            "event": "started",
            "sub_sid": SECOND,
            "ts": NOW + 1,
            "parent_sid": PARENT,
            "parent_turn": 1,
            "type": "explore",
            "description": "bad-resumed-from",
            "resumed_from": bad_from,
        });
        append_raw(&f.index(), format!("{line}\n").as_bytes());
    }
    assert!(follower.poll().is_empty());
    let listed = store.list_project(&ListFilter::default()).unwrap();
    assert_eq!(listed.subagents.len(), 1);
    assert_eq!(listed.subagents[0].sub_sid, FIRST);

    // 4. Multi-hardlink index refused by Follower without mutating offset
    let idx_alias = f._temp.path.join("idx-alias");
    fs::hard_link(f.index(), &idx_alias).unwrap();
    assert!(follower.poll().is_empty());
    fs::remove_file(&idx_alias).unwrap();
    store
        .append_event(&Event::completed(FIRST.into(), NOW + 2, Tokens::default()))
        .unwrap();
    let pushes = follower.poll();
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0].event, "completed");
}
