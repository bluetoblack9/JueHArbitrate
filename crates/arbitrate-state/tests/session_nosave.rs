use std::path::Path;

use arbitrate_core::types::Message;
use arbitrate_state::session::{LoadWarning, Session, SessionError, Store};

#[path = "../../../tests/support/mod.rs"]
mod support;
use support::{TempRoot, snapshot_tree};

fn user_msg(content: &str) -> Message {
    Message {
        role: "user".into(),
        content: content.into(),
        ..Message::default()
    }
}

#[test]
fn nosave_uncreated_dirs_stay_none() {
    let tmp = TempRoot::new("nosave-uncreated");
    let (home_key, home_val) = tmp.seek_home_uncreated_env();
    let (sess_key, sess_val) = tmp.seek_sessions_dir_uncreated_env();
    assert_eq!(home_key, "SEEK_HOME");
    assert_eq!(sess_key, "SEEK_SESSIONS_DIR");

    let home_path = Path::new(&home_val);
    let sess_override_path = Path::new(&sess_val);
    assert_eq!(snapshot_tree(home_path), None);
    assert_eq!(snapshot_tree(sess_override_path), None);

    // 分别验证经 SEEK_SESSIONS_DIR、SEEK_HOME 与 os_home 解析均零写盘
    let store_override = Store::resolve_from(Some(&sess_val), Some(&home_val), None).unwrap();
    let store_home = Store::resolve_from(None, Some(&home_val), None).unwrap();
    assert_eq!(store_override.dir(), sess_override_path);
    assert_eq!(store_home.dir(), home_path.join("sessions"));

    let id = "20260121-103045-0123456789abcdef";
    for store in [&store_override, &store_home] {
        assert_eq!(store.list().unwrap().0.len(), 0);
        assert_eq!(store.latest_id().unwrap(), None);
        assert_eq!(store.latest().unwrap(), None);
        assert_eq!(store.latest_readonly().unwrap(), None);
        assert!(matches!(store.load(id), Err(SessionError::NotFound { .. })));
        assert!(matches!(
            store.load_committed_prefix_readonly(id),
            Err(SessionError::NotFound { .. })
        ));
        assert!(matches!(
            store.load_header(id),
            Err(SessionError::NotFound { .. })
        ));
        assert!(matches!(
            store.read_messages_page(id, 0, 10),
            Err(SessionError::NotFound { .. })
        ));
        assert!(matches!(
            store.open_for_resume(id),
            Err(SessionError::NotFound { .. })
        ));
    }

    assert_eq!(snapshot_tree(home_path), None);
    assert_eq!(snapshot_tree(sess_override_path), None);
}

#[test]
fn nosave_readonly_resume_with_torn_tail_makes_zero_disk_writes() {
    let tmp = TempRoot::new("nosave-readonly-torn");
    let (_, sess_val) = tmp.seek_sessions_dir_env();
    let sess_dir = Path::new(&sess_val);
    let store = Store::at(sess_dir).unwrap();

    let sess =
        Session::new_at("deepseek-chat", "/repo", "sys", false, false, 1_768_991_445).unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();
    writer.append_message(user_msg("committed 1")).unwrap();
    writer.save_atomic_at(1_768_991_500).unwrap();
    writer
        .append_message(user_msg("uncommitted complete"))
        .unwrap();
    drop(writer);

    // 移除 .lock 并追加截断半行，模拟无锁既有损坏会话
    let lock_path = sess_dir.join(format!("{id}.lock"));
    std::fs::remove_file(&lock_path).unwrap();
    let jsonl_path = sess_dir.join(format!("{id}.jsonl"));
    let mut bytes = std::fs::read(&jsonl_path).unwrap();
    bytes.extend_from_slice(br#"{"role":"assistant","content":"truncated"#);
    std::fs::write(&jsonl_path, &bytes).unwrap();

    let before = snapshot_tree(sess_dir).expect("sessions dir exists");
    let outcome = store.load_committed_prefix_readonly(&id).unwrap();
    assert_eq!(outcome.session.id, id);
    assert_eq!(outcome.session.messages.len(), 1);
    assert_eq!(outcome.session.messages[0].content, "committed 1");
    assert_eq!(
        outcome.warnings,
        vec![LoadWarning::UncommittedTailSkippedReadonly {
            complete_lines: 1,
            had_corrupt_or_truncated_tail: true,
        }]
    );

    // 调用其余只读方法亦不得创建 .lock 或修改文件
    assert_eq!(store.latest_id().unwrap().as_deref(), Some(id.as_str()));
    assert!(store.latest_readonly().unwrap().is_some());
    assert_eq!(store.load_header(&id).unwrap().id, id);
    let page = store.read_messages_page(&id, 0, 10).unwrap();
    assert_eq!(page.raw_messages.len(), 2);

    let after = snapshot_tree(sess_dir).expect("sessions dir exists");
    assert_eq!(after, before);
    assert!(!lock_path.exists());
}

#[test]
fn latest_with_torn_tail_keeps_selected_id_across_read_modes() {
    let tmp = TempRoot::new("nosave-latest-torn");
    let (_, sess_val) = tmp.seek_sessions_dir_env();
    let sess_dir = Path::new(&sess_val);
    let store = Store::at(sess_dir).unwrap();

    // 会话 A：创建时间更早，但 updated_at 更晚，且尾部有未提交截断半行
    let s_a = Session::new_at("deepseek-chat", "/repo/a", "", false, false, 1_768_991_000).unwrap();
    let id_a = s_a.id.clone();
    let mut w_a = store.create(s_a).unwrap();
    w_a.append_message(user_msg("a committed")).unwrap();
    w_a.save_atomic_at(1_768_992_000).unwrap();
    drop(w_a);

    // 会话 B：创建时间更晚，但 updated_at 更早，干净完整
    let s_b = Session::new_at("deepseek-chat", "/repo/b", "", false, false, 1_768_991_500).unwrap();
    let id_b = s_b.id.clone();
    let mut w_b = store.create(s_b).unwrap();
    w_b.append_message(user_msg("b committed")).unwrap();
    w_b.save_atomic_at(1_768_991_500).unwrap();
    drop(w_b);

    // 删除双方 .lock，并仅给 A 追加未提交截断半行
    let lock_a = sess_dir.join(format!("{id_a}.lock"));
    let lock_b = sess_dir.join(format!("{id_b}.lock"));
    std::fs::remove_file(&lock_a).unwrap();
    std::fs::remove_file(&lock_b).unwrap();

    let jsonl_a = sess_dir.join(format!("{id_a}.jsonl"));
    let jsonl_b = sess_dir.join(format!("{id_b}.jsonl"));
    let mut bytes_a = std::fs::read(&jsonl_a).unwrap();
    bytes_a.extend_from_slice(br#"{"role":"user","content":"torn"#);
    std::fs::write(&jsonl_a, &bytes_a).unwrap();
    let bytes_b_before = std::fs::read(&jsonl_b).unwrap();

    let snap_before = snapshot_tree(sess_dir);

    // latest_id 选中 A
    let selected = store.latest_id().unwrap().expect("latest_id");
    assert_eq!(selected, id_a);

    // latest 不得回退 B，必须对 A 返回 CorruptTail
    let err = store.latest().unwrap_err();
    assert!(
        matches!(err, SessionError::CorruptTail { .. }),
        "got {err:?}"
    );

    // latest_readonly 返回 A 的已提交前缀与告警
    let ro = store.latest_readonly().unwrap().expect("latest_readonly");
    assert_eq!(ro.session.id, id_a);
    assert_eq!(ro.session.messages.len(), 1);
    assert_eq!(ro.session.messages[0].content, "a committed");
    assert_eq!(
        ro.warnings,
        vec![LoadWarning::UncommittedTailSkippedReadonly {
            complete_lines: 0,
            had_corrupt_or_truncated_tail: true,
        }]
    );

    // 上述只读操作零写盘
    assert_eq!(snapshot_tree(sess_dir), snap_before);

    // 持久化续作选中同一 ID，原子截断 A 的未提交尾段并创建保留 A 的 .lock
    let resumed = store.open_for_resume(&selected).unwrap();
    assert_eq!(resumed.writer.id(), id_a);
    assert_eq!(resumed.writer.session().messages.len(), 1);
    assert_eq!(
        resumed.warnings,
        vec![LoadWarning::UncommittedTailTruncated {
            complete_lines: 0,
            had_corrupt_or_truncated_tail: true,
        }]
    );
    drop(resumed);

    assert!(lock_a.exists());
    assert!(!lock_b.exists());
    assert_eq!(std::fs::read(&jsonl_b).unwrap(), bytes_b_before);

    // A 已恢复干净，现可无告警严格 load
    let clean_a = store.load(&id_a).unwrap();
    assert!(clean_a.warnings.is_empty());
    assert_eq!(clean_a.session.messages.len(), 1);
}
