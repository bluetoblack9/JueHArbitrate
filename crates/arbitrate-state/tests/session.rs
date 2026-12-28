use std::path::Path;

use arbitrate_core::types::{FilePart, ImagePart, Message, ToolCall, Usage};
use arbitrate_state::session::{Session, SessionError, Store, load_from, save_to, save_to_at};

#[path = "../../../tests/support/mod.rs"]
mod support;
use support::TempRoot;

fn user_msg(content: &str) -> Message {
    Message {
        role: "user".into(),
        content: content.into(),
        ..Message::default()
    }
}

fn assistant_msg(content: &str) -> Message {
    Message {
        role: "assistant".into(),
        ..user_msg(content)
    }
}

struct ChildGuard {
    child: Option<std::process::Child>,
}

impl ChildGuard {
    fn spawn(mut cmd: std::process::Command) -> Self {
        let child = cmd.spawn().expect("spawn lock helper child");
        Self { child: Some(child) }
    }

    fn wait_with_timeout(mut self, timeout: std::time::Duration) -> std::process::Output {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let status = self
                .child
                .as_mut()
                .expect("child present")
                .try_wait()
                .expect("try_wait child");
            match status {
                Some(_) => {
                    let child = self.child.take().expect("child present");
                    return child.wait_with_output().expect("collect child output");
                }
                None if std::time::Instant::now() >= deadline => {
                    if let Some(mut child) = self.child.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    panic!("lock helper child timed out after {timeout:?}");
                }
                None => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn run_lock_helper(
    dir: &Path,
    id: &str,
    mode: &str,
    timeout: std::time::Duration,
) -> std::process::Output {
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(std::env::current_exe().expect("locate integration-test binary"));
    cmd.args([
        "--exact",
        "lock_helper_attempt_open_or_create",
        "--nocapture",
    ])
    .env("ARBITRATE_TEST_LOCK_HELPER_DIR", dir)
    .env("ARBITRATE_TEST_LOCK_HELPER_ID", id)
    .env("ARBITRATE_TEST_LOCK_HELPER_MODE", mode)
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let out = ChildGuard::spawn(cmd).wait_with_timeout(timeout);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let marker = format!("checked:{mode}");
    assert!(
        out.status.success() && stdout.lines().any(|line| line == marker),
        "mode={mode} stdout={stdout} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test]
fn lock_helper_attempt_open_or_create() {
    let Some(dir) = std::env::var_os("ARBITRATE_TEST_LOCK_HELPER_DIR") else {
        return; // 非子进程模式直接跳过
    };
    let id = std::env::var("ARBITRATE_TEST_LOCK_HELPER_ID").expect("helper id");
    let mode = std::env::var("ARBITRATE_TEST_LOCK_HELPER_MODE").expect("helper mode");
    let store = Store::at(Path::new(&dir)).expect("store");
    match mode.as_str() {
        "open_locked" => {
            let err = store
                .open_for_resume(&id)
                .expect_err("second resume must fail");
            assert!(matches!(err, SessionError::Locked { .. }), "got {err:?}");
        }
        "create_locked" => {
            let mut s =
                Session::new_at("deepseek-flash", "/tmp", "", false, false, 1_768_991_445).unwrap();
            s.id = id.clone();
            let err = store.create(s).expect_err("second create must fail");
            assert!(matches!(err, SessionError::Locked { .. }), "got {err:?}");
        }
        "create_committed_locked" => {
            let mut s =
                Session::new_at("deepseek-flash", "/tmp", "", false, false, 1_768_991_445).unwrap();
            s.id = id.clone();
            s.messages.push(user_msg("prefilled"));
            let err = store
                .create_committed_at(s, 1_768_991_500)
                .expect_err("locked create_committed_at must fail");
            assert!(matches!(err, SessionError::Locked { .. }), "got {err:?}");
        }
        "save_to_reserved" => {
            let mut s =
                Session::new_at("deepseek-flash", "/tmp", "", false, false, 1_768_991_445).unwrap();
            s.id = id.clone();
            let target = Path::new(&dir).join(format!("{id}.jsonl"));
            let err = save_to(&target, &mut s).unwrap_err();
            assert!(
                matches!(err, SessionError::InvalidDestination { .. }),
                "got {err:?}"
            );
        }
        "open_ok" => {
            let outcome = store.open_for_resume(&id).expect("resume after release");
            assert_eq!(outcome.writer.id(), id);
        }
        other => panic!("unknown helper mode: {other}"),
    }
    println!("\nchecked:{mode}");
}

#[test]
fn two_process_lock_contention_rejects_second_writer() {
    let tmp = TempRoot::new("session-lock-2proc");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let sess = Session::new_at(
        "deepseek-flash",
        "/tmp/proj",
        "sys",
        false,
        false,
        1_768_991_445,
    )
    .unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();
    writer.append_message(user_msg("turn 1 in-flight")).unwrap();
    let jsonl_path = tmp.path.as_path().join(format!("{id}.jsonl"));
    let lock_path = tmp.path.as_path().join(format!("{id}.lock"));
    let before_bytes = std::fs::read(&jsonl_path).unwrap();

    // 两个托管写入口遇到正在使用的锁，独立保存拒绝托管目标。
    for mode in ["open_locked", "create_locked", "save_to_reserved"] {
        let out = run_lock_helper(
            tmp.path.as_path(),
            &id,
            mode,
            std::time::Duration::from_secs(5),
        );
        assert!(
            out.status.success(),
            "mode={mode} stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            std::fs::read(&jsonl_path).unwrap(),
            before_bytes,
            "mode={mode} mutated file"
        );
    }

    writer.save_atomic_at(1_768_991_500).unwrap();
    drop(writer);
    // 释放写者后 <id>.lock 稳定保留不删除，且第二进程现可正常续作
    assert!(lock_path.exists(), "lock file must be preserved after drop");
    let out = run_lock_helper(
        tmp.path.as_path(),
        &id,
        "open_ok",
        std::time::Duration::from_secs(5),
    );
    assert!(
        out.status.success(),
        "open_ok stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn save_to_rejects_managed_transcript_and_lock_destinations() {
    let tmp = TempRoot::new("session-saveto-lock");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let sess = Session::new_at(
        "deepseek-flash",
        "/tmp/proj",
        "sys",
        false,
        false,
        1_768_991_445,
    )
    .unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();
    writer.append_message(user_msg("protected")).unwrap();
    writer.save_atomic_at(1_768_991_450).unwrap();
    let target = tmp.path.as_path().join(format!("{id}.jsonl"));
    let lock = tmp.path.as_path().join(format!("{id}.lock"));
    let before_bytes = std::fs::read(&target).unwrap();
    assert!(lock.exists());

    // 包括大小写及 Windows 尾随点号别名，所有受保留路径都提前拒绝。
    let mut intruder =
        Session::new_at("other-model", "/tmp/other", "", true, true, 1_768_991_999).unwrap();
    for name in [
        format!("{id}.jsonl"),
        format!("{id}.JSONL"),
        format!("{id}.lock"),
        format!("{id}.LOCK"),
    ] {
        let dest = tmp.path.as_path().join(name);
        assert!(matches!(
            save_to(&dest, &mut intruder),
            Err(SessionError::InvalidDestination { .. })
        ));
        assert!(matches!(
            save_to_at(&dest, &mut intruder, 1_768_992_000),
            Err(SessionError::InvalidDestination { .. })
        ));
    }
    #[cfg(windows)]
    for name in [format!("{id}.JSONL."), format!("{id}.LOCK ")] {
        let dest = tmp.path.as_path().join(name);
        assert!(matches!(
            save_to(&dest, &mut intruder),
            Err(SessionError::InvalidDestination { .. })
        ));
    }
    assert_eq!(std::fs::read(&target).unwrap(), before_bytes);

    let out = run_lock_helper(
        tmp.path.as_path(),
        &id,
        "save_to_reserved",
        std::time::Duration::from_secs(5),
    );
    assert!(out.status.success());
    drop(writer);
    // 锁释放后可在 Windows（强制锁）与 Unix 上安全读取并验证 .lock 未被改写。
    assert_eq!(std::fs::read(&lock).unwrap(), b"");
    // 释放锁后，另一个 ID 的会话也不能覆盖原有托管记录。
    assert!(matches!(
        save_to(&target, &mut intruder),
        Err(SessionError::InvalidDestination { .. })
    ));
    assert_eq!(std::fs::read(&target).unwrap(), before_bytes);
    assert_eq!(std::fs::read(&lock).unwrap(), b"");
}

#[cfg(any(unix, windows))]
#[test]
fn save_to_rejects_hard_link_to_managed_session() {
    let tmp = TempRoot::new("session-hardlink");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let session = Session::new_at("model", "", "", false, false, 1_768_991_445).unwrap();
    let writer = store.create(session).unwrap();
    let managed = writer.path().to_owned();
    let before = std::fs::read(&managed).unwrap();
    let alias = tmp.path.join("standalone.jsonl");
    std::fs::hard_link(&managed, &alias).unwrap();

    let mut other = Session::new_at("other", "", "", false, false, 1_768_992_000).unwrap();
    assert!(matches!(
        save_to_at(&alias, &mut other, 1_768_992_005),
        Err(SessionError::InvalidDestination { path }) if path == alias
    ));
    assert_eq!(std::fs::read(&managed).unwrap(), before);
    assert_eq!(std::fs::read(&alias).unwrap(), before);
    assert!(!tmp.path.join("standalone.jsonl.lock").exists());
}

#[test]
fn create_same_id_locked_and_already_exists_preserves_bytes() {
    let tmp = TempRoot::new("session-create-same-id");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let sess = Session::new_at(
        "deepseek-flash",
        "/tmp/proj",
        "sys",
        false,
        false,
        1_768_991_445,
    )
    .unwrap();
    let id = sess.id.clone();
    let writer = store.create(sess.clone()).unwrap();
    // 首行已原子发布，无锁 load / load_header 立即可读
    assert_eq!(store.load_header(&id).unwrap().id, id);
    assert_eq!(store.load(&id).unwrap().session.committed_message_count, 0);
    let jsonl_path = tmp.path.as_path().join(format!("{id}.jsonl"));
    let original_bytes = std::fs::read(&jsonl_path).unwrap();

    // ① 持锁期间第二写者 create() 返回 Locked
    let out = run_lock_helper(
        tmp.path.as_path(),
        &id,
        "create_locked",
        std::time::Duration::from_secs(5),
    );
    assert!(out.status.success());
    assert_eq!(std::fs::read(&jsonl_path).unwrap(), original_bytes);

    // ② 释放锁后同 ID 再次 create() 返回 AlreadyExists 且原文件字节保持不变
    drop(writer);
    let mut duplicate = Session::new_at("other", "/other", "", true, false, 1_768_991_999).unwrap();
    duplicate.id = id.clone();
    assert!(matches!(
        store.create(duplicate),
        Err(SessionError::AlreadyExists { .. })
    ));
    assert_eq!(std::fs::read(&jsonl_path).unwrap(), original_bytes);
}

#[test]
fn open_for_resume_before_line1_published_returns_locked() {
    let tmp = TempRoot::new("session-pre-publish-race");
    let store = Store::at(tmp.path.as_path()).unwrap();
    store.ensure_dir().unwrap();
    let id = "20260121-103045-0123456789abcdef";
    let lock_path = tmp.path.as_path().join(format!("{id}.lock"));
    // 模拟创建者已取得 <id>.lock 但尚未 rename 发布 <id>.jsonl 的窗口
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    lock_file.try_lock().unwrap();
    assert!(!tmp.path.as_path().join(format!("{id}.jsonl")).exists());

    let out = run_lock_helper(
        tmp.path.as_path(),
        id,
        "open_locked",
        std::time::Duration::from_secs(5),
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Mirror SessionLock::drop. A concurrently forked child can still hold
    // this open file description between fork and exec, even with CLOEXEC.
    lock_file.unlock().unwrap();
    drop(lock_file);
    // 锁释放且首行从未发布时返回 NotFound
    assert!(matches!(
        store.open_for_resume(id),
        Err(SessionError::NotFound { .. })
    ));
}

#[test]
fn lock_io_error_is_not_misreported_as_locked() {
    let tmp = TempRoot::new("session-lock-io");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let session =
        Session::new_at("deepseek-flash", "/tmp", "", false, false, 1_768_991_445).unwrap();
    let id = session.id.clone();
    let lock_path = tmp.path.join(format!("{id}.lock"));
    std::fs::create_dir(&lock_path).unwrap();
    for err in [
        store.create(session).expect_err("lock I/O failure"),
        store.open_for_resume(&id).expect_err("lock I/O failure"),
    ] {
        let SessionError::Io { path, .. } = err else {
            panic!("expected lock I/O error, got {err:?}");
        };
        assert_eq!(
            path.canonicalize().unwrap(),
            lock_path.canonicalize().unwrap()
        );
    }
    assert!(lock_path.is_dir());
    assert!(!tmp.path.join(format!("{id}.jsonl")).exists());
}

#[test]
fn open_for_resume_normalizes_missing_trailing_newline_before_append() {
    let tmp = TempRoot::new("session-missing-eol-resume");
    let store = Store::at(tmp.path.as_path()).unwrap();
    // 场景 A：仅首行（committed=0）且缺尾部 '\n'
    let s0 = Session::new_at("deepseek-flash", "/tmp", "", false, false, 1_768_991_445).unwrap();
    let id0 = s0.id.clone();
    drop(store.create(s0).unwrap());
    let p0 = tmp.path.as_path().join(format!("{id0}.jsonl"));
    let raw0 = std::fs::read_to_string(&p0).unwrap();
    std::fs::write(&p0, raw0.trim_end_matches('\n')).unwrap();
    let res0 = store.open_for_resume(&id0).unwrap();
    assert!(res0.warnings.is_empty());
    let mut w0 = res0.writer;
    w0.append_message(user_msg("after header without eol"))
        .unwrap();
    let page0 = store.read_messages_page(&id0, 0, 10).unwrap();
    assert_eq!(page0.raw_messages.len(), 1);
    w0.save_atomic_at(1_768_991_460).unwrap();
    drop(w0);
    assert_eq!(store.load(&id0).unwrap().session.messages.len(), 1);

    // 场景 B：有已提交消息（committed=1）且最后一条消息缺尾部 '\n'
    let s1 = Session::new_at("deepseek-flash", "/tmp", "", false, false, 1_768_991_445).unwrap();
    let id1 = s1.id.clone();
    let mut w1 = store.create(s1).unwrap();
    w1.append_message(user_msg("first")).unwrap();
    w1.save_atomic_at(1_768_991_450).unwrap();
    drop(w1);
    let p1 = tmp.path.as_path().join(format!("{id1}.jsonl"));
    let raw1 = std::fs::read_to_string(&p1).unwrap();
    std::fs::write(&p1, raw1.trim_end_matches('\n')).unwrap();
    let res1 = store.open_for_resume(&id1).unwrap();
    assert!(res1.warnings.is_empty());
    let mut w1 = res1.writer;
    w1.append_message(assistant_msg("second")).unwrap();
    let page1 = store.read_messages_page(&id1, 0, 10).unwrap();
    assert_eq!(page1.raw_messages.len(), 2);
    w1.save_atomic_at(1_768_991_470).unwrap();
    drop(w1);
    let loaded = store.load(&id1).unwrap();
    assert!(loaded.warnings.is_empty());
    assert_eq!(loaded.session.messages.len(), 2);
    assert_eq!(loaded.session.messages[1].content, "second");
}

#[test]
fn multi_turn_save_atomic_and_reopen_per_append_visibility() {
    let tmp = TempRoot::new("session-multi-turn");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let sess = Session::new_at(
        "deepseek-flash",
        "/tmp/proj",
        "sys",
        false,
        false,
        1_768_991_445,
    )
    .unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();

    // Turn 1
    writer.append_message(user_msg("turn 1 user")).unwrap();
    writer
        .append_message(assistant_msg("turn 1 assistant"))
        .unwrap();
    writer.update_metadata(|m| {
        *m.turns = 1;
        *m.cumulative_cost_usd = 0.0125;
    });
    writer.save_atomic_at(1_768_991_500).unwrap();

    // Turn 2: save_atomic 后按次重开追加，无锁 read_messages_page 必须立即可见 Turn 2 消息
    writer.append_message(user_msg("turn 2 user")).unwrap();
    let page = store.read_messages_page(&id, 0, 10).unwrap();
    assert_eq!(page.raw_messages.len(), 3);
    assert!(page.raw_messages[2].contains("turn 2 user"));

    writer
        .append_message(assistant_msg("turn 2 assistant"))
        .unwrap();
    writer.update_metadata(|m| {
        *m.turns = 2;
        *m.cumulative_cost_usd = 0.025;
    });
    writer.save_atomic_at(1_768_991_600).unwrap();
    drop(writer);

    // 重启后 load 与 open_for_resume 均完整恢复两轮全部 4 条消息与锁定成本
    let loaded = store.load(&id).unwrap();
    assert!(loaded.warnings.is_empty());
    assert_eq!(loaded.session.messages.len(), 4);
    assert_eq!(loaded.session.turns, 2);
    assert!((loaded.session.cumulative_cost_usd - 0.025).abs() < 1e-12);
    let resumed = store.open_for_resume(&id).unwrap();
    assert!(resumed.warnings.is_empty());
    assert_eq!(resumed.writer.session().messages.len(), 4);
}

#[test]
fn fork_requires_initial_commit_before_append() {
    let tmp = TempRoot::new("session-fork-initial-commit");
    let store = Store::at(tmp.path.as_path()).unwrap();

    let parent_sess =
        Session::new_at("deepseek-chat", "/repo", "sys", false, false, 1_768_991_445).unwrap();
    let parent_id = parent_sess.id.clone();
    let mut parent_writer = store.create(parent_sess).unwrap();
    parent_writer.append_message(user_msg("parent q1")).unwrap();
    parent_writer
        .append_message(assistant_msg("parent a1"))
        .unwrap();
    parent_writer.update_metadata(|m| {
        *m.turns = 1;
        *m.cumulative_cost_usd = 0.03;
    });
    parent_writer.save_atomic_at(1_768_991_500).unwrap();
    let parent_snapshot = parent_writer.session().clone();
    drop(parent_writer);

    let parent_bytes_before = std::fs::read(tmp.path.join(format!("{parent_id}.jsonl"))).unwrap();

    let child_sess = parent_snapshot.fork_at(1_768_991_600).unwrap();
    let child_id = child_sess.id.clone();
    let mut child_writer = store.create(child_sess).unwrap();

    // create 后子文件只有首行，分页无消息
    let child_jsonl = tmp.path.join(format!("{child_id}.jsonl"));
    let child_bytes_after_create = std::fs::read(&child_jsonl).unwrap();
    assert_eq!(
        store
            .read_messages_page(&child_id, 0, 10)
            .unwrap()
            .raw_messages
            .len(),
        0
    );

    // 首次保存前追加返回 AppendRecoveryRequired，子文件字节和内存历史保持原样
    let err = child_writer
        .append_message(user_msg("child before initial commit"))
        .unwrap_err();
    assert!(
        matches!(err, SessionError::AppendRecoveryRequired { ref id } if id == &child_id),
        "got {err:?}"
    );
    assert_eq!(
        std::fs::read(&child_jsonl).unwrap(),
        child_bytes_after_create
    );
    assert_eq!(child_writer.session().messages.len(), 2);
    assert_eq!(child_writer.session().committed_message_count, 0);

    // 首次保存成功后追加一条消息，分页按继承历史、新消息的顺序返回
    child_writer.save_atomic_at(1_768_991_610).unwrap();
    child_writer.append_message(user_msg("child q2")).unwrap();
    let page = store.read_messages_page(&child_id, 0, 10).unwrap();
    assert_eq!(page.raw_messages.len(), 3);
    assert!(page.raw_messages[0].contains("parent q1"));
    assert!(page.raw_messages[1].contains("parent a1"));
    assert!(page.raw_messages[2].contains("child q2"));

    child_writer.save_atomic_at(1_768_991_620).unwrap();
    drop(child_writer);

    let loaded = store.load(&child_id).unwrap();
    assert_eq!(loaded.session.parent_id, parent_id);
    assert_eq!(loaded.session.messages.len(), 3);
    assert_eq!(loaded.session.messages[0].content, "parent q1");
    assert_eq!(loaded.session.messages[1].content, "parent a1");
    assert_eq!(loaded.session.messages[2].content, "child q2");
    assert_eq!(
        std::fs::read(tmp.path.join(format!("{parent_id}.jsonl"))).unwrap(),
        parent_bytes_before
    );
}

#[test]
fn create_append_commit_and_load_roundtrip() {
    let tmp = TempRoot::new("session-roundtrip");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let mut sess = Session::new_at(
        "deepseek-reasoner",
        "/repo/app",
        "be terse",
        true,
        false,
        1_768_991_445,
    )
    .unwrap();
    sess.goal = "ship m2".into();
    sess.effort = "high".into();
    sess.tools = vec!["bash".into(), "read".into()];
    let id = sess.id.clone();

    let mut writer = store.create(sess).unwrap();
    assert_eq!(writer.id(), id);
    assert!(writer.path().is_absolute());

    writer.append_message(user_msg("hello")).unwrap();
    writer
        .append_message(Message {
            role: "assistant".into(),
            content: "thinking".into(),
            reasoning_content: "internal chain".into(),
            predicted_next: "run tests".into(),
            ..Default::default()
        })
        .unwrap();
    writer.update_metadata(|m| {
        *m.turns = 1;
        *m.tool_calls = 3;
        *m.usage = Usage {
            prompt_tokens: 120,
            completion_tokens: 45,
            total_tokens: 165,
            prompt_cache_hit_tokens: 100,
            prompt_cache_miss_tokens: 20,
        };
        *m.cumulative_cost_usd = 0.0425;
    });
    writer.save_atomic_at(1_768_991_500).unwrap();
    drop(writer);

    let loaded = store.load(&id).unwrap();
    assert!(loaded.warnings.is_empty());
    let s = &loaded.session;
    assert_eq!(s.id, id);
    assert_eq!(s.model, "deepseek-reasoner");
    assert!(s.yolo);
    assert!(!s.plan);
    assert_eq!(s.goal, "ship m2");
    assert_eq!(s.effort, "high");
    assert_eq!(s.tools, vec!["bash", "read"]);
    assert_eq!(s.turns, 1);
    assert_eq!(s.tool_calls, 3);
    assert_eq!(s.usage.prompt_cache_hit_tokens, 100);
    assert!((s.cumulative_cost_usd - 0.0425).abs() < 1e-12);
    assert_eq!(s.committed_message_count, 2);
    assert_eq!(s.messages.len(), 2);
    assert_eq!(s.messages[1].reasoning_content, "internal chain");
    assert_eq!(s.messages[1].predicted_next, "run tests");
}

#[test]
fn save_to_and_load_from_arbitrary_path_roundtrip_and_validation() {
    let tmp = TempRoot::new("session-save-to-from");
    let nested = tmp.path.join("nested").join("transcript.jsonl");
    let mut sess =
        Session::new_at("deepseek-chat", "/repo", "sys", false, true, 1_768_991_445).unwrap();
    sess.messages.push(user_msg("exported user"));
    sess.messages.push(assistant_msg("exported assistant"));

    save_to_at(&nested, &mut sess, 1_768_991_777).unwrap();
    assert_eq!(sess.updated_at, 1_768_991_777);
    assert_eq!(sess.committed_message_count, 2);
    let sibling_lock = tmp.path.join("nested").join("transcript.jsonl.lock");
    assert!(sibling_lock.exists());

    // 独立 transcript 文件名可与 header.id 不同
    let loaded = load_from(&nested).unwrap();
    assert!(loaded.warnings.is_empty());
    assert_eq!(loaded.session.id, sess.id);
    assert_eq!(loaded.session.messages.len(), 2);
    assert_eq!(loaded.session.messages[1].content, "exported assistant");

    // 拒绝空路径、无文件名、.lock 后缀及非普通文件
    assert!(matches!(
        save_to(Path::new(""), &mut sess),
        Err(SessionError::EmptyPath)
    ));
    assert!(matches!(
        load_from(Path::new("")),
        Err(SessionError::EmptyPath)
    ));
    assert!(matches!(
        save_to(Path::new("."), &mut sess),
        Err(SessionError::InvalidDestination { .. })
    ));
    assert!(matches!(
        save_to(&tmp.path.join("notes.lock"), &mut sess),
        Err(SessionError::InvalidDestination { .. })
    ));
    assert!(matches!(
        save_to(&tmp.path.join("notes.LOCK"), &mut sess),
        Err(SessionError::InvalidDestination { .. })
    ));
    let dir_target = tmp.path.join("dir_as_file.jsonl");
    std::fs::create_dir(&dir_target).unwrap();
    assert!(matches!(
        save_to(&dir_target, &mut sess),
        Err(SessionError::InvalidDestination { .. })
    ));

    #[cfg(unix)]
    {
        let real_target = tmp.path.join("real.jsonl");
        std::fs::write(&real_target, b"protected").unwrap();
        let link_target = tmp.path.join("link.jsonl");
        std::os::unix::fs::symlink(&real_target, &link_target).unwrap();
        assert!(matches!(
            save_to(&link_target, &mut sess),
            Err(SessionError::InvalidDestination { .. })
        ));
        assert_eq!(std::fs::read(&real_target).unwrap(), b"protected");
    }

    #[cfg(windows)]
    {
        assert!(matches!(
            save_to(&tmp.path.join("transcript.jsonl:stream"), &mut sess),
            Err(SessionError::InvalidDestination { .. })
        ));
        assert!(matches!(
            save_to(&tmp.path.join("transcript.jsonl."), &mut sess),
            Err(SessionError::InvalidDestination { .. })
        ));
        assert!(matches!(
            save_to(&tmp.path.join("transcript.jsonl "), &mut sess),
            Err(SessionError::InvalidDestination { .. })
        ));
    }

    // load_from 对缺失文件返回 NotFound，对非法首行 ID 或未知版本报错
    assert!(matches!(
        load_from(&tmp.path.join("missing.jsonl")),
        Err(SessionError::NotFound { .. })
    ));
    let bad_id_path = tmp.path.join("bad-id.jsonl");
    let bad_header = serde_json::json!({
        "schema_version": 1,
        "id": "not-canonical",
        "created_at": 1_768_991_445i64,
        "updated_at": 1_768_991_445i64,
        "committed_message_count": 0
    });
    std::fs::write(&bad_id_path, format!("{bad_header}\n")).unwrap();
    assert!(matches!(
        load_from(&bad_id_path),
        Err(SessionError::InvalidId(_))
    ));
}

#[test]
fn header_omits_empty_optional_fields_and_preserves_non_empty() {
    let tmp = TempRoot::new("session-header-omit");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let min_sess =
        Session::new_at("deepseek-chat", "/repo", "", false, false, 1_768_991_445).unwrap();
    let min_id = min_sess.id.clone();
    drop(store.create(min_sess).unwrap());
    let line1 = std::fs::read_to_string(tmp.path.join(format!("{min_id}.jsonl"))).unwrap();
    let val: serde_json::Value = serde_json::from_str(line1.trim()).unwrap();
    let obj = val.as_object().unwrap();
    for omitted in [
        "plan",
        "goal",
        "system_prompt",
        "parent_id",
        "effort",
        "tools",
    ] {
        assert!(!obj.contains_key(omitted), "{omitted} must be omitted");
    }

    let mut full =
        Session::new_at("deepseek-chat", "/repo", "sys", false, true, 1_768_991_445).unwrap();
    full.goal = "refactor".into();
    full.effort = "medium".into();
    full.parent_id = min_id.clone();
    full.tools = vec!["write".into()];
    let full_id = full.id.clone();
    drop(store.create(full).unwrap());
    let loaded = store.load(&full_id).unwrap().session;
    assert!(loaded.plan);
    assert_eq!(loaded.goal, "refactor");
    assert_eq!(loaded.effort, "medium");
    assert_eq!(loaded.system_prompt, "sys");
    assert_eq!(loaded.parent_id, min_id);
    assert_eq!(loaded.tools, vec!["write"]);
}

#[test]
fn save_atomic_leaves_no_tmp_and_sets_0600_mode() {
    let tmp = TempRoot::new("session-atomic-perms");
    let sessions_dir = tmp.path.join("sessions");
    let store = Store::at(&sessions_dir).unwrap();
    let sess = Session::new_at("deepseek-chat", "/repo", "", false, false, 1_768_991_445).unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();
    writer.append_message(user_msg("hi")).unwrap();
    writer.save_atomic_at(1_768_991_500).unwrap();
    drop(writer);

    let entries: Vec<String> = std::fs::read_dir(&sessions_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!entries.iter().any(|n| n.ends_with(".tmp")));
    assert!(sessions_dir.join(format!("{id}.jsonl")).is_file());
    assert!(sessions_dir.join(format!("{id}.lock")).is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(&sessions_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = std::fs::metadata(sessions_dir.join(format!("{id}.jsonl")))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
        let lock_mode = std::fs::metadata(sessions_dir.join(format!("{id}.lock")))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(lock_mode, 0o600);
    }
}

#[test]
fn store_rejects_empty_traversal_and_non_canonical_ids() {
    let tmp = TempRoot::new("session-bad-ids");
    let store = Store::at(tmp.path.as_path()).unwrap();

    for bad_id in [
        "",
        ".",
        "..",
        "../20260121-103045-0123456789abcdef",
        "a/b",
        "a\\b",
        "x.y",
        "20260121-103045-0123456789ABCDEF",
        "20260121-103045-01234",
        "CON",
        "NUL",
        "COM1",
        "LPT1",
    ] {
        assert!(matches!(
            store.load(bad_id),
            Err(SessionError::InvalidId(_))
        ));
        assert!(matches!(
            store.load_committed_prefix_readonly(bad_id),
            Err(SessionError::InvalidId(_))
        ));
        assert!(matches!(
            store.load_header(bad_id),
            Err(SessionError::InvalidId(_))
        ));
        assert!(matches!(
            store.open_for_resume(bad_id),
            Err(SessionError::InvalidId(_))
        ));
        assert!(matches!(
            store.read_messages_page(bad_id, 0, 10),
            Err(SessionError::InvalidId(_))
        ));

        let mut sess = Session::new_at("m", "/cwd", "", false, false, 1_768_991_445).unwrap();
        sess.id = bad_id.to_string();
        assert!(matches!(
            store.create(sess),
            Err(SessionError::InvalidId(_))
        ));
    }
}

#[test]
fn latest_empty_and_picks_most_recently_updated() {
    let tmp = TempRoot::new("session-latest");
    let uncreated = tmp.path.join("does-not-exist");
    let store_missing = Store::at(&uncreated).unwrap();
    assert_eq!(store_missing.latest_id().unwrap(), None);
    assert_eq!(store_missing.latest().unwrap(), None);
    assert_eq!(store_missing.latest_readonly().unwrap(), None);

    let dir = tmp.path.join("sessions");
    let store = Store::at(&dir).unwrap();
    store.ensure_dir().unwrap();
    assert_eq!(store.latest_id().unwrap(), None);

    let s1 = Session::new_at("m", "/cwd", "", false, false, 1_768_991_000).unwrap();
    let id1 = s1.id.clone();
    let mut w1 = store.create(s1).unwrap();

    let s2 = Session::new_at("m", "/cwd", "", false, false, 1_768_991_500).unwrap();
    let id2 = s2.id.clone();
    let w2 = store.create(s2).unwrap();
    drop(w2);

    // s1 创建更早，但随后更新至更晚时间
    w1.save_atomic_at(1_768_992_000).unwrap();
    drop(w1);

    assert_eq!(store.latest_id().unwrap().as_deref(), Some(id1.as_str()));
    assert_eq!(store.latest().unwrap().unwrap().session.id, id1);
    assert_eq!(store.latest_readonly().unwrap().unwrap().session.id, id1);
    assert_ne!(id1, id2);

    // Equal update timestamps use ascending canonical IDs, independently of enumeration order.
    let mut w2 = store.open_for_resume(&id2).unwrap().writer;
    w2.save_atomic_at(1_768_992_000).unwrap();
    drop(w2);
    assert_eq!(store.latest_id().unwrap().as_deref(), Some(id1.as_str()));
}

#[test]
fn list_sorted_newest_first_and_collects_corrupt_errors() {
    let tmp = TempRoot::new("session-list");
    let store = Store::at(tmp.path.as_path()).unwrap();

    let mut s_old = Session::new_at("m", "/cwd", "", false, false, 1_768_991_000).unwrap();
    s_old.id = "20260121-100000-0000000000000001".into();
    let mut s_tie_b = Session::new_at("m", "/cwd", "", false, false, 1_768_992_000).unwrap();
    s_tie_b.id = "20260121-100000-bbbbbbbbbbbbbbbb".into();
    let mut s_tie_a = Session::new_at("m", "/cwd", "", false, false, 1_768_992_000).unwrap();
    s_tie_a.id = "20260121-100000-aaaaaaaaaaaaaaaa".into();

    drop(store.create(s_old).unwrap());
    drop(store.create(s_tie_b).unwrap());
    drop(store.create(s_tie_a).unwrap());

    // 写入坏首行和非法版本
    std::fs::write(
        tmp.path.join("20260121-100000-cccccccccccccccc.jsonl"),
        "{corrupt json\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path.join("20260121-100000-dddddddddddddddd.jsonl"),
        "{\"schema_version\":2,\"id\":\"20260121-100000-dddddddddddddddd\",\"created_at\":1,\"updated_at\":1,\"committed_message_count\":0}\n",
    )
    .unwrap();
    std::fs::write(tmp.path.join("not-canonical.jsonl"), "{}\n").unwrap();
    // 忽略 .tmp 和 .lock 和非 .jsonl
    std::fs::write(tmp.path.join("orphan.tmp"), "ignore").unwrap();
    std::fs::write(tmp.path.join("notes.txt"), "ignore").unwrap();

    let (infos, errs) = store.list().unwrap();
    let ids: Vec<&str> = infos.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "20260121-100000-aaaaaaaaaaaaaaaa",
            "20260121-100000-bbbbbbbbbbbbbbbb",
            "20260121-100000-0000000000000001",
        ]
    );
    assert_eq!(errs.len(), 3);
}

#[test]
fn fork_creates_independent_child_and_roundtrips_parent_id() {
    let tmp = TempRoot::new("session-fork-roundtrip");
    let store = Store::at(tmp.path.as_path()).unwrap();

    let parent =
        Session::new_at("deepseek-chat", "/repo", "sys", false, false, 1_768_991_445).unwrap();
    let parent_id = parent.id.clone();
    let mut pw = store.create(parent).unwrap();
    pw.append_message(Message {
        role: "assistant".into(),
        tool_calls: vec![ToolCall {
            index: Some(1),
            id: "call_1".into(),
            kind: "function".into(),
            name: "read".into(),
            arguments: "{}".into(),
        }],
        ..Default::default()
    })
    .unwrap();
    pw.append_message(Message {
        role: "tool".into(),
        tool_call_id: "call_1".into(),
        content: "ok".into(),
        ..Default::default()
    })
    .unwrap();
    pw.save_atomic_at(1_768_991_500).unwrap();
    let parent_snap = pw.session().clone();
    drop(pw);

    let child = parent_snap.fork_at(1_768_991_600).unwrap();
    let child_id = child.id.clone();
    let mut cw = store.create(child).unwrap();
    cw.save_atomic_at(1_768_991_610).unwrap();
    drop(cw);

    let loaded_child = store.load(&child_id).unwrap().session;
    assert_eq!(loaded_child.parent_id, parent_id);
    assert_eq!(loaded_child.messages.len(), 2);
    assert_eq!(loaded_child.messages[0].tool_calls[0].id, "call_1");
    assert_eq!(loaded_child.messages[0].tool_calls[0].index, None);
}

#[test]
fn roundtrip_images_strips_url_and_preserves_files_and_strips_tool_index() {
    let tmp = TempRoot::new("session-media-roundtrip");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let sess = Session::new_at("deepseek-chat", "/repo", "", false, false, 1_768_991_445).unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();

    writer
        .append_message(Message {
            role: "user".into(),
            content: "look".into(),
            images: vec![ImagePart {
                asset: "aabbccddeeff.png".into(),
                url: "data:image/png;base64,SECRET_INLINE".into(),
            }],
            files: vec![FilePart {
                asset: "112233445566.pdf".into(),
                file_id: "file-remote-1".into(),
                expires_at: 1_800_000_000,
                purpose: "assistants".into(),
            }],
            ..Default::default()
        })
        .unwrap();
    writer
        .append_message(Message {
            role: "assistant".into(),
            tool_calls: vec![ToolCall {
                index: Some(7),
                id: "tc_1".into(),
                kind: "function".into(),
                name: "bash".into(),
                arguments: "{\"cmd\":\"ls\"}".into(),
            }],
            ..Default::default()
        })
        .unwrap();
    writer.save_atomic_at(1_768_991_500).unwrap();
    drop(writer);

    let raw = std::fs::read_to_string(tmp.path.join(format!("{id}.jsonl"))).unwrap();
    assert!(!raw.contains("SECRET_INLINE"));
    assert!(!raw.contains("\"index\""));

    let loaded = store.load(&id).unwrap().session;
    assert_eq!(loaded.messages[0].images[0].asset, "aabbccddeeff.png");
    assert_eq!(loaded.messages[0].images[0].url, "");
    assert_eq!(
        loaded.messages[0].files[0],
        FilePart {
            asset: "112233445566.pdf".into(),
            file_id: "file-remote-1".into(),
            expires_at: 1_800_000_000,
            purpose: "assistants".into(),
        }
    );
    assert_eq!(loaded.messages[1].tool_calls[0].index, None);
    assert_eq!(loaded.messages[1].tool_calls[0].id, "tc_1");
}

#[test]
fn store_at_and_load_header_semantics() {
    assert!(matches!(Store::at(""), Err(SessionError::EmptyPath)));

    // resolve_from 优先级及零写盘语义
    let s1 = Store::resolve_from(
        Some("/custom/sessions"),
        Some("/custom/home"),
        Some(Path::new("/os/home")),
    )
    .unwrap();
    assert_eq!(s1.dir(), Path::new("/custom/sessions"));

    let s2 =
        Store::resolve_from(Some(""), Some("/custom/home"), Some(Path::new("/os/home"))).unwrap();
    assert_eq!(s2.dir(), Path::new("/custom/home/sessions"));

    let s3 = Store::resolve_from(None, None, Some(Path::new("/os/home"))).unwrap();
    assert_eq!(
        s3.dir(),
        Path::new("/os/home").join(".arbitrate").join("sessions")
    );

    assert!(Store::resolve_from(None, None, None).is_err());

    let tmp = TempRoot::new("session-store-at-header");
    let lazy_dir = tmp.path.join("lazy-sessions");
    let store = Store::at(&lazy_dir).unwrap();
    assert!(!lazy_dir.exists());

    store.ensure_dir().unwrap();
    assert!(lazy_dir.is_dir());

    let missing_id = "20260121-103045-0123456789abcdef";
    assert!(matches!(
        store.load_header(missing_id),
        Err(SessionError::NotFound { .. })
    ));
}

#[test]
fn read_messages_page_pagination_empty_and_predicted_next() {
    let tmp = TempRoot::new("session-paging");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let sess = Session::new_at("deepseek-chat", "/repo", "", false, false, 1_768_991_445).unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();

    // 空会话分页
    let empty_page = store.read_messages_page(&id, 0, 5).unwrap();
    assert!(empty_page.raw_messages.is_empty());
    assert!(!empty_page.has_more);

    // limit = 0 返回 InvalidPagination
    assert!(matches!(
        store.read_messages_page(&id, 0, 0),
        Err(SessionError::InvalidPagination {
            offset: 0,
            limit: 0
        })
    ));

    writer.append_message(user_msg("m0")).unwrap();
    let mut m1 = assistant_msg("m1");
    m1.predicted_next = "git diff".into();
    writer.append_message(m1).unwrap();
    writer.append_message(user_msg("m2")).unwrap();
    writer.save_atomic_at(1_768_991_500).unwrap();
    drop(writer);

    let p1 = store.read_messages_page(&id, 0, 2).unwrap();
    assert_eq!(p1.raw_messages.len(), 2);
    assert!(p1.has_more);
    assert!(p1.raw_messages[1].contains("\"predicted_next\":\"git diff\""));

    let p2 = store.read_messages_page(&id, 2, 2).unwrap();
    assert_eq!(p2.raw_messages.len(), 1);
    assert!(!p2.has_more);
    assert!(p2.raw_messages[0].contains("m2"));

    let p3 = store.read_messages_page(&id, 10, 2).unwrap();
    assert!(p3.raw_messages.is_empty());
    assert!(!p3.has_more);
}

#[test]
fn list_project_oldest_first_and_skips_forks() {
    let tmp = TempRoot::new("session-list-project");
    let store = Store::at(tmp.path.as_path()).unwrap();

    let proj_a = "/workspace/project-a";
    let proj_b = "/workspace/project-b";
    let pid_a = arbitrate_core::paths::project_id(Path::new(proj_a));
    let pid_empty = arbitrate_core::paths::project_id(Path::new("/workspace/empty"));

    assert!(store.list_project(&pid_empty).unwrap().is_empty());

    let s1 = Session::new_at("m", proj_a, "", false, false, 1_768_991_000).unwrap();
    let id1 = s1.id.clone();
    let mut w1 = store.create(s1).unwrap();
    w1.save_atomic_at(1_768_992_000).unwrap(); // updated_at 更晚
    let snap1 = w1.session().clone();
    drop(w1);

    let s2 = Session::new_at("m", proj_a, "", false, false, 1_768_991_500).unwrap();
    let id2 = s2.id.clone();
    let w2 = store.create(s2).unwrap();
    drop(w2);

    // fork 即使同一项目也应跳过
    let forked = snap1.fork_at(1_768_992_100).unwrap();
    drop(store.create(forked).unwrap());

    // 不同项目也应跳过
    let other = Session::new_at("m", proj_b, "", false, false, 1_768_991_800).unwrap();
    drop(store.create(other).unwrap());

    let list_a = store.list_project(&pid_a).unwrap();
    let got_ids: Vec<&str> = list_a.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(got_ids, vec![id2.as_str(), id1.as_str()]);
    assert!(store.list_project(&pid_empty).unwrap().is_empty());
}

#[test]
fn writer_update_metadata_and_repair_semantics() {
    let tmp = TempRoot::new("session-writer-repair");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let sess = Session::new_at("deepseek-chat", "/repo", "", false, false, 1_768_991_445).unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();

    writer.update_metadata(|m| {
        *m.model = "deepseek-reasoner".into();
        *m.plan = true;
        *m.goal = "new goal".into();
    });
    assert_eq!(writer.session().model, "deepseek-reasoner");
    assert!(writer.session().plan);
    assert_eq!(writer.session().goal, "new goal");

    writer.append_message(user_msg("hi")).unwrap();
    writer
        .append_message(Message {
            role: "assistant".into(),
            tool_calls: vec![ToolCall {
                index: None,
                id: "call_orphan".into(),
                kind: "function".into(),
                name: "bash".into(),
                arguments: "{}".into(),
            }],
            ..Default::default()
        })
        .unwrap();
    writer.save_atomic_at(1_768_991_500).unwrap();

    let dropped = writer.repair();
    assert_eq!(dropped, 1);
    // 保留旧 committed_message_count，且在下一次 save_atomic 前阻止 append
    assert_eq!(writer.session().committed_message_count, 2);
    assert_eq!(writer.session().messages.len(), 1);
    assert!(matches!(
        writer.append_message(user_msg("blocked")),
        Err(SessionError::AppendRecoveryRequired { .. })
    ));

    writer.save_atomic_at(1_768_991_600).unwrap();
    writer.append_message(user_msg("after repair")).unwrap();
    writer.save_atomic_at(1_768_991_700).unwrap();
    drop(writer);

    let loaded = store.load(&id).unwrap().session;
    assert_eq!(loaded.messages.len(), 2);
    assert_eq!(loaded.messages[1].content, "after repair");

    // 仅发生空 tool content 回填（dropped == 0）时同样必须标记 needs_rewrite
    let mut w2 = store.open_for_resume(&id).unwrap().writer;
    w2.append_message(Message {
        role: "assistant".into(),
        tool_calls: vec![ToolCall {
            index: None,
            id: "call_ok".into(),
            kind: "function".into(),
            name: "bash".into(),
            arguments: "{}".into(),
        }],
        ..Default::default()
    })
    .unwrap();
    w2.append_message(Message {
        role: "tool".into(),
        tool_call_id: "call_ok".into(),
        content: String::new(),
        ..Default::default()
    })
    .unwrap();
    w2.save_atomic_at(1_768_991_800).unwrap();
    assert_eq!(w2.repair(), 0);
    assert!(matches!(
        w2.append_message(user_msg("blocked after backfill")),
        Err(SessionError::AppendRecoveryRequired { .. })
    ));
    w2.save_atomic_at(1_768_991_900).unwrap();
    drop(w2);
    let reloaded = store.load(&id).unwrap().session;
    assert_eq!(reloaded.messages[3].content, "(no output)");
}

#[test]
fn replace_committed_messages_guards_dirty_writers_and_preserves_commit_boundary() {
    let tmp = TempRoot::new("session-replace-committed");
    let store = Store::at(tmp.path.join("sessions")).unwrap();
    let sess =
        Session::new_at("deepseek-chat", "/repo", "sys", false, false, 1_768_991_445).unwrap();
    let id = sess.id.clone();
    let mut writer = store.create(sess).unwrap();
    writer.append_message(user_msg("turn 1")).unwrap();
    writer.append_message(assistant_msg("reply 1")).unwrap();
    writer.save_atomic_at(1_768_991_500).unwrap();

    // Unchanged messages keep needs_rewrite == false and leave append_message unblocked.
    let same = writer.session().messages.clone();
    writer.replace_committed_messages(same).unwrap();
    writer.append_message(user_msg("uncommitted")).unwrap();

    // Dirty writer (uncommitted append) must be rejected with AppendRecoveryRequired.
    assert!(matches!(
        writer.replace_committed_messages(vec![user_msg("cannot replace")]),
        Err(SessionError::AppendRecoveryRequired { .. })
    ));
    writer.save_atomic_at(1_768_991_510).unwrap();

    // Changed messages keep old committed_message_count, set needs_rewrite, and block append until save_atomic.
    let replaced = vec![user_msg("repaired only")];
    writer.replace_committed_messages(replaced.clone()).unwrap();
    assert_eq!(writer.session().committed_message_count, 3);
    assert_eq!(writer.session().messages, replaced);
    assert!(matches!(
        writer.append_message(user_msg("blocked")),
        Err(SessionError::AppendRecoveryRequired { .. })
    ));
    assert!(matches!(
        writer.replace_committed_messages(vec![user_msg("second replace blocked")]),
        Err(SessionError::AppendRecoveryRequired { .. })
    ));

    // Same writer lock and bound ID commit the rewrite cleanly.
    assert_eq!(writer.id(), id);
    writer.save_atomic_at(1_768_991_520).unwrap();
    writer
        .append_message(assistant_msg("after rewrite"))
        .unwrap();
    writer.save_atomic_at(1_768_991_530).unwrap();
    drop(writer);

    let reloaded = store.load(&id).unwrap().session;
    assert_eq!(reloaded.messages.len(), 2);
    assert_eq!(reloaded.messages[0].content, "repaired only");
    assert_eq!(reloaded.messages[1].content, "after rewrite");
}

#[test]
fn create_committed_at_publishes_full_child_allows_immediate_append_and_guards_lock_and_exists() {
    let tmp = TempRoot::new("session-create-committed");
    let store = Store::at(tmp.path.as_path()).unwrap();

    let parent =
        Session::new_at("deepseek-chat", "/repo", "sys", false, false, 1_768_991_445).unwrap();
    let parent_id = parent.id.clone();
    drop(store.create(parent).unwrap());

    let mut child = Session::new_at(
        "deepseek-reasoner",
        "/repo",
        "child sys",
        true,
        false,
        1_768_991_600,
    )
    .unwrap();
    child.parent_id = parent_id.clone();
    child.effort = "high".into();
    child.tools = vec!["bash".into(), "read".into()];
    child.turns = 2;
    child.tool_calls = 4;
    child.usage = Usage {
        prompt_tokens: 200,
        completion_tokens: 80,
        total_tokens: 280,
        prompt_cache_hit_tokens: 150,
        prompt_cache_miss_tokens: 50,
    };
    child.cumulative_cost_usd = 0.0875;
    child.messages = vec![user_msg("branched q1"), assistant_msg("branched a1")];
    let child_id = child.id.clone();

    let mut writer = store.create_committed_at(child, 1_768_991_610).unwrap();
    assert_eq!(writer.id(), child_id);
    assert_eq!(writer.session().updated_at, 1_768_991_610);
    assert_eq!(writer.session().committed_message_count, 2);
    assert_eq!(writer.session().messages.len(), 2);

    // 首次发布后，无锁读取即可见完整首行与全部预置消息
    let pre_append_loaded = store.load(&child_id).unwrap();
    assert!(pre_append_loaded.warnings.is_empty());
    assert_eq!(pre_append_loaded.session.committed_message_count, 2);
    assert_eq!(pre_append_loaded.session.messages.len(), 2);
    assert_eq!(pre_append_loaded.session.parent_id, parent_id);
    assert_eq!(pre_append_loaded.session.effort, "high");
    assert_eq!(pre_append_loaded.session.tools, vec!["bash", "read"]);
    assert_eq!(pre_append_loaded.session.usage.total_tokens, 280);
    assert!((pre_append_loaded.session.cumulative_cost_usd - 0.0875).abs() < 1e-12);

    // 锁争用：另一句柄持锁期间调用 create_committed_at 返回 Locked
    let jsonl_path = tmp.path.join(format!("{child_id}.jsonl"));
    let bytes_before_locked = std::fs::read(&jsonl_path).unwrap();
    let out = run_lock_helper(
        tmp.path.as_path(),
        &child_id,
        "create_committed_locked",
        std::time::Duration::from_secs(5),
    );
    assert!(out.status.success());
    assert_eq!(std::fs::read(&jsonl_path).unwrap(), bytes_before_locked);

    // 返回的 SessionWriter 可立即 append_message + save_atomic_at
    writer.append_message(user_msg("follow-up q2")).unwrap();
    let page = store.read_messages_page(&child_id, 0, 10).unwrap();
    assert_eq!(page.raw_messages.len(), 3);
    assert!(page.raw_messages[2].contains("follow-up q2"));

    writer.save_atomic_at(1_768_991_620).unwrap();
    let committed_bytes = std::fs::read(&jsonl_path).unwrap();
    drop(writer);

    let loaded = store.load(&child_id).unwrap();
    assert!(loaded.warnings.is_empty());
    let s = &loaded.session;
    assert_eq!(s.parent_id, parent_id);
    assert_eq!(s.effort, "high");
    assert_eq!(s.tools, vec!["bash", "read"]);
    assert_eq!(s.turns, 2);
    assert_eq!(s.tool_calls, 4);
    assert_eq!(s.usage.prompt_tokens, 200);
    assert_eq!(s.usage.completion_tokens, 80);
    assert_eq!(s.usage.total_tokens, 280);
    assert_eq!(s.usage.prompt_cache_hit_tokens, 150);
    assert_eq!(s.usage.prompt_cache_miss_tokens, 50);
    assert!((s.cumulative_cost_usd - 0.0875).abs() < 1e-12);
    assert_eq!(s.updated_at, 1_768_991_620);
    assert_eq!(s.committed_message_count, 3);
    assert_eq!(s.messages.len(), 3);
    assert_eq!(s.messages[0].content, "branched q1");
    assert_eq!(s.messages[1].content, "branched a1");
    assert_eq!(s.messages[2].content, "follow-up q2");

    // 锁释放后同 ID 再次调用 create_committed_at 返回 AlreadyExists，且原文件字节完全未受损
    let mut duplicate =
        Session::new_at("other-model", "/other", "", false, true, 1_768_991_999).unwrap();
    duplicate.id = child_id.clone();
    duplicate.messages.push(user_msg("intruder"));
    assert!(matches!(
        store.create_committed_at(duplicate, 1_768_992_000),
        Err(SessionError::AlreadyExists { id }) if id == child_id
    ));
    assert_eq!(std::fs::read(&jsonl_path).unwrap(), committed_bytes);
}

#[test]
fn goal_header_roundtrip() {
    let root = TempRoot::new("goal-header");
    let path = root.path.join("session.jsonl");
    let mut session = Session::new("model", "", "", false, false).unwrap();
    for condition in ["", "目标\nsecond line", ""] {
        session.goal = condition.to_owned();
        save_to(&path, &mut session).unwrap();
        let bytes = std::fs::read_to_string(&path).unwrap();
        assert_eq!(bytes.contains("\"goal\""), !condition.is_empty());
        assert_eq!(load_from(&path).unwrap().session.goal, condition);
    }
}
