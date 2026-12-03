use arbitrate_core::types::Message;
use arbitrate_state::session::{LoadWarning, Session, SessionError, Store};

#[path = "../../../tests/support/mod.rs"]
mod support;
use support::TempRoot;

const ID_1: &str = "20260121-103045-0123456789abcdef";
const INVALID_UTF8_MESSAGE: &[u8] = b"{\"role\":\"user\",\"extension\":\"\xff\"}";

fn user_msg(content: &str) -> Message {
    Message {
        role: "user".into(),
        content: content.into(),
        ..Message::default()
    }
}

fn header_json(id: &str, version: u32, committed: usize) -> String {
    serde_json::json!({
        "schema_version": version,
        "id": id,
        "created_at": 1_768_991_445i64,
        "updated_at": 1_768_991_500i64,
        "model": "deepseek-chat",
        "cwd": "/repo",
        "committed_message_count": committed
    })
    .to_string()
}

fn msg_json(role: &str, content: &str) -> String {
    serde_json::json!({
        "role": role,
        "content": content
    })
    .to_string()
}

fn write_raw_session(dir: &std::path::Path, id: &str, content: &[u8]) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(format!("{id}.jsonl"));
    std::fs::write(&p, content).unwrap();
    p
}

#[test]
fn matrix_invalid_header_and_unknown_version_and_oob_all_four_error() {
    let tmp = TempRoot::new("corruption-header");
    let store = Store::at(tmp.path.as_path()).unwrap();

    // 1a. 非法首行（空文件、坏 JSON、未知字段中有无效 UTF-8）。
    let header = header_json(ID_1, 1, 0);
    let mut bad_utf8_header = header.strip_suffix('}').unwrap().as_bytes().to_vec();
    bad_utf8_header.extend_from_slice(b",\"extension\":\"\xff\"}\n");
    let cases_bad_header = [Vec::new(), b"{not-json\n".to_vec(), bad_utf8_header];
    for raw in cases_bad_header {
        let p = write_raw_session(&tmp.path, ID_1, &raw);
        assert!(matches!(
            store.load(ID_1),
            Err(SessionError::InvalidHeader(_))
        ));
        assert!(matches!(
            store.load_committed_prefix_readonly(ID_1),
            Err(SessionError::InvalidHeader(_))
        ));
        assert!(matches!(
            store.open_for_resume(ID_1),
            Err(SessionError::InvalidHeader(_))
        ));
        assert!(matches!(
            store.read_messages_page(ID_1, 0, 10),
            Err(SessionError::InvalidHeader(_))
        ));
        assert!(matches!(
            store.load_header(ID_1),
            Err(SessionError::InvalidHeader(_))
        ));
        assert_eq!(std::fs::read(&p).unwrap(), raw);
    }

    // 1b. 未知 schema_version（完整字段与最小字段均应报错）
    for raw in [
        format!("{}\n", header_json(ID_1, 2, 0)).into_bytes(),
        b"{\"schema_version\":2}\n".to_vec(),
    ] {
        let p = write_raw_session(&tmp.path, ID_1, &raw);
        assert!(matches!(
            store.load(ID_1),
            Err(SessionError::UnsupportedSchemaVersion { found: 2 })
        ));
        assert!(matches!(
            store.load_committed_prefix_readonly(ID_1),
            Err(SessionError::UnsupportedSchemaVersion { found: 2 })
        ));
        assert!(matches!(
            store.open_for_resume(ID_1),
            Err(SessionError::UnsupportedSchemaVersion { found: 2 })
        ));
        assert!(matches!(
            store.read_messages_page(ID_1, 0, 10),
            Err(SessionError::UnsupportedSchemaVersion { found: 2 })
        ));
        assert_eq!(std::fs::read(&p).unwrap(), raw);
    }

    // 1c. 首行 ID 与文件名不匹配
    let other_id = "20260121-103045-ffffffffffffffff";
    let mismatch_raw = format!("{}\n", header_json(other_id, 1, 0)).into_bytes();
    let p = write_raw_session(&tmp.path, ID_1, &mismatch_raw);
    assert!(matches!(
        store.load(ID_1),
        Err(SessionError::HeaderIdMismatch { .. })
    ));
    assert!(matches!(
        store.load_committed_prefix_readonly(ID_1),
        Err(SessionError::HeaderIdMismatch { .. })
    ));
    assert!(matches!(
        store.open_for_resume(ID_1),
        Err(SessionError::HeaderIdMismatch { .. })
    ));
    assert!(matches!(
        store.read_messages_page(ID_1, 0, 10),
        Err(SessionError::HeaderIdMismatch { .. })
    ));
    assert_eq!(std::fs::read(&p).unwrap(), mismatch_raw);

    // 1d. committed_message_count 越界
    let oob_raw = format!(
        "{}\n{}\n",
        header_json(ID_1, 1, 3),
        msg_json("user", "only one")
    )
    .into_bytes();
    let p = write_raw_session(&tmp.path, ID_1, &oob_raw);
    assert!(matches!(
        store.load(ID_1),
        Err(SessionError::CommittedCountOutOfBounds {
            committed: 3,
            actual: 1
        })
    ));
    assert!(matches!(
        store.load_committed_prefix_readonly(ID_1),
        Err(SessionError::CommittedCountOutOfBounds {
            committed: 3,
            actual: 1
        })
    ));
    assert!(matches!(
        store.open_for_resume(ID_1),
        Err(SessionError::CommittedCountOutOfBounds {
            committed: 3,
            actual: 1
        })
    ));
    assert!(matches!(
        store.read_messages_page(ID_1, 0, 10),
        Err(SessionError::CommittedCountOutOfBounds {
            committed: 3,
            actual: 1
        })
    ));
    assert_eq!(std::fs::read(&p).unwrap(), oob_raw);
}

#[test]
fn matrix_corrupt_committed_prefix_all_four_error() {
    let tmp = TempRoot::new("corruption-committed-bad");
    let store = Store::at(tmp.path.as_path()).unwrap();

    let bad_lines: [&[u8]; 5] = [
        b"{bad json",
        b"{\"role\":\"\"}",
        b"   ",
        b"{\"role\":\"user\",\"content\":\"half",
        INVALID_UTF8_MESSAGE,
    ];
    let prefix = format!("{}\n{}\n", header_json(ID_1, 1, 2), msg_json("user", "ok"));
    for bad in bad_lines {
        let mut raw = prefix.as_bytes().to_vec();
        raw.extend_from_slice(bad);
        raw.push(b'\n');
        let p = write_raw_session(&tmp.path, ID_1, &raw);
        assert!(
            matches!(
                store.load(ID_1),
                Err(SessionError::InvalidMessage { line: 3, .. })
            ),
            "bad={bad:?}"
        );
        assert!(matches!(
            store.load_committed_prefix_readonly(ID_1),
            Err(SessionError::InvalidMessage { line: 3, .. })
        ));
        assert!(matches!(
            store.open_for_resume(ID_1),
            Err(SessionError::InvalidMessage { line: 3, .. })
        ));
        assert!(matches!(
            store.read_messages_page(ID_1, 0, 10),
            Err(SessionError::InvalidMessage { line: 3, .. })
        ));
        assert_eq!(std::fs::read(&p).unwrap(), raw);
    }
}

#[test]
fn matrix_uncommitted_complete_json_tail_four_entries() {
    let tmp = TempRoot::new("corruption-tail-complete");
    let store = Store::at(tmp.path.as_path()).unwrap();

    // 使用非规范格式化的自定义首行（含同版本扩展字段与固定 updated_at），验证截断恢复原样保留首行字节
    let custom_header = format!(
        "{{\"schema_version\":1,\"id\":\"{ID_1}\",\"created_at\":1768991445,\"updated_at\":1768991555,\"committed_message_count\":1,\"custom_ext\":\"keep-me\"}}"
    );
    let committed_line = msg_json("user", "committed");
    let prefix_bytes = format!("{custom_header}\n{committed_line}\n").into_bytes();
    for terminal_lf in ["", "\n"] {
        let tail = format!(
            "{}\n{}{terminal_lf}",
            msg_json("assistant", "in-flight 1"),
            msg_json("user", "in-flight 2")
        );
        let mut full_bytes = prefix_bytes.clone();
        full_bytes.extend_from_slice(tail.as_bytes());
        let p = write_raw_session(&tmp.path, ID_1, &full_bytes);

        // 1. load: 明确告警 UncommittedTailIgnored，仅返回已提交前缀，零改动
        let loaded = store
            .load(ID_1)
            .unwrap_or_else(|err| panic!("terminal_lf={terminal_lf:?}: {err:?}"));
        assert_eq!(loaded.session.messages.len(), 1);
        assert_eq!(loaded.session.messages[0].content, "committed");
        assert_eq!(
            loaded.warnings,
            vec![LoadWarning::UncommittedTailIgnored { complete_lines: 2 }]
        );
        assert_eq!(std::fs::read(&p).unwrap(), full_bytes);

        // 2. load_committed_prefix_readonly: 告警 UncommittedTailSkippedReadonly，仅返回已提交前缀，零改动
        let ro = store.load_committed_prefix_readonly(ID_1).unwrap();
        assert_eq!(ro.session.messages.len(), 1);
        assert_eq!(ro.session.messages[0].content, "committed");
        assert_eq!(
            ro.warnings,
            vec![LoadWarning::UncommittedTailSkippedReadonly {
                complete_lines: 2,
                had_corrupt_or_truncated_tail: false,
            }]
        );
        assert_eq!(std::fs::read(&p).unwrap(), full_bytes);

        // 3. read_messages_page: 返回全部 3 条记录（含进行中记录）
        let page = store.read_messages_page(ID_1, 0, 10).unwrap();
        assert_eq!(page.raw_messages.len(), 3);
        assert!(!page.has_more);
        assert_eq!(std::fs::read(&p).unwrap(), full_bytes);

        // 4. open_for_resume: 告警并原子截断重写至原始已提交前缀字节（保留 updated_at 与 custom_ext）
        let resumed = store.open_for_resume(ID_1).unwrap();
        assert_eq!(
            resumed.warnings,
            vec![LoadWarning::UncommittedTailTruncated {
                complete_lines: 2,
                had_corrupt_or_truncated_tail: false,
            }]
        );
        assert_eq!(resumed.writer.session().messages.len(), 1);
        assert_eq!(resumed.writer.session().messages[0].content, "committed");
        assert_eq!(resumed.writer.session().updated_at, 1_768_991_555);
        drop(resumed);

        let after_resume_bytes = std::fs::read(&p).unwrap();
        assert_eq!(after_resume_bytes, prefix_bytes);
        let after_str = String::from_utf8(after_resume_bytes).unwrap();
        assert!(after_str.contains("\"custom_ext\":\"keep-me\""));
    }
}

#[test]
fn matrix_uncommitted_truncated_and_corrupt_tail_four_entries() {
    let tmp = TempRoot::new("corruption-tail-torn");
    let store = Store::at(tmp.path.as_path()).unwrap();

    let custom_header = format!(
        "{{\"schema_version\":1,\"id\":\"{ID_1}\",\"created_at\":1768991445,\"updated_at\":1768991555,\"committed_message_count\":1,\"custom_ext\":\"keep-torn\"}}"
    );
    let committed_line = msg_json("user", "committed");
    let prefix_bytes = format!("{custom_header}\n{committed_line}\n").into_bytes();

    // 含 1 条完整未提交消息 + 1 条 EOF 截断半行
    let mut full_bytes = prefix_bytes.clone();
    full_bytes.extend_from_slice(format!("{}\n", msg_json("assistant", "partial-ok")).as_bytes());
    full_bytes.extend_from_slice(br#"{"role":"user","content":"cut"#);
    let p = write_raw_session(&tmp.path, ID_1, &full_bytes);

    // 1. load: 硬报错 CorruptTail，字节不变
    assert!(matches!(
        store.load(ID_1),
        Err(SessionError::CorruptTail { line: 4, .. })
    ));
    assert_eq!(std::fs::read(&p).unwrap(), full_bytes);

    // 2. load_committed_prefix_readonly: 告警并越过残尾只读已提交前缀，字节不变
    let ro = store.load_committed_prefix_readonly(ID_1).unwrap();
    assert_eq!(ro.session.messages.len(), 1);
    assert_eq!(
        ro.warnings,
        vec![LoadWarning::UncommittedTailSkippedReadonly {
            complete_lines: 1,
            had_corrupt_or_truncated_tail: true,
        }]
    );
    assert_eq!(std::fs::read(&p).unwrap(), full_bytes);

    // 3. read_messages_page: 跳过 EOF 无换行未完行，返回已提交 + 1 条完整未提交，字节不变
    let page = store.read_messages_page(ID_1, 0, 10).unwrap();
    assert_eq!(page.raw_messages.len(), 2);
    assert_eq!(std::fs::read(&p).unwrap(), full_bytes);

    // 4. open_for_resume: 告警并原子截断重写至原始已提交前缀
    let resumed = store.open_for_resume(ID_1).unwrap();
    assert_eq!(
        resumed.warnings,
        vec![LoadWarning::UncommittedTailTruncated {
            complete_lines: 1,
            had_corrupt_or_truncated_tail: true,
        }]
    );
    assert_eq!(resumed.writer.session().messages.len(), 1);
    drop(resumed);

    assert_eq!(std::fs::read(&p).unwrap(), prefix_bytes);
}

#[test]
fn matrix_invalid_utf8_uncommitted_tail_four_entries() {
    let tmp = TempRoot::new("corruption-tail-utf8");
    let store = Store::at(tmp.path.as_path()).unwrap();
    let prefix_bytes = format!(
        "{}\n{}\n",
        header_json(ID_1, 1, 1),
        msg_json("user", "committed")
    )
    .into_bytes();

    // An invalid byte in an ignored field remains corruption if the JSON is also torn.
    let torn = &INVALID_UTF8_MESSAGE[..INVALID_UTF8_MESSAGE.len() - 1];
    for (record, terminal_lf) in [
        (INVALID_UTF8_MESSAGE, b"".as_slice()),
        (INVALID_UTF8_MESSAGE, b"\n".as_slice()),
        (torn, b"".as_slice()),
    ] {
        let mut full_bytes = prefix_bytes.clone();
        full_bytes
            .extend_from_slice(format!("{}\n", msg_json("assistant", "valid tail")).as_bytes());
        full_bytes.extend_from_slice(record);
        full_bytes.extend_from_slice(terminal_lf);
        let p = write_raw_session(&tmp.path, ID_1, &full_bytes);

        assert!(matches!(
            store.load(ID_1),
            Err(SessionError::CorruptTail { line: 4, .. })
        ));
        assert_eq!(std::fs::read(&p).unwrap(), full_bytes);

        let ro = store.load_committed_prefix_readonly(ID_1).unwrap();
        assert_eq!(ro.session.messages.len(), 1);
        assert_eq!(ro.session.messages[0].content, "committed");
        assert_eq!(
            ro.warnings,
            vec![LoadWarning::UncommittedTailSkippedReadonly {
                complete_lines: 1,
                had_corrupt_or_truncated_tail: true,
            }]
        );
        assert_eq!(std::fs::read(&p).unwrap(), full_bytes);

        assert!(matches!(
            store.read_messages_page(ID_1, 0, 10),
            Err(SessionError::CorruptTail { line: 4, .. })
        ));
        assert_eq!(std::fs::read(&p).unwrap(), full_bytes);

        let resumed = store.open_for_resume(ID_1).unwrap();
        assert_eq!(resumed.writer.session().messages.len(), 1);
        assert_eq!(resumed.writer.session().messages[0].content, "committed");
        assert_eq!(
            resumed.warnings,
            vec![LoadWarning::UncommittedTailTruncated {
                complete_lines: 1,
                had_corrupt_or_truncated_tail: true,
            }]
        );
        drop(resumed);
        assert_eq!(std::fs::read(&p).unwrap(), prefix_bytes);
    }
}

#[test]
fn read_messages_page_validates_committed_outside_window_and_tail_eof_rules() {
    let tmp = TempRoot::new("corruption-paging-fixtures");
    let store = Store::at(tmp.path.as_path()).unwrap();

    // 第一组：已提交前缀的请求窗口 [0, 1) 之外写入完整坏行或截断半行，分页仍硬报错
    for outside in [
        "{bad-outside\n",
        "{\"role\":\"user\",\"content\":\"cut-outside",
    ] {
        let raw = format!(
            "{}\n{}\n{}\n{}",
            header_json(ID_1, 1, 3),
            msg_json("user", "m0"),
            msg_json("assistant", "m1"),
            outside
        )
        .into_bytes();
        let p = write_raw_session(&tmp.path, ID_1, &raw);
        let err = store.read_messages_page(ID_1, 0, 1).unwrap_err();
        assert!(
            matches!(err, SessionError::InvalidMessage { line: 4, .. }),
            "outside={outside:?}, got {err:?}"
        );
        assert_eq!(std::fs::read(&p).unwrap(), raw);
    }

    // 第二组：合法已提交前缀后分别写入：
    // (a) 有效 JSON 且缺 LF -> 可见
    let raw_valid_no_lf = format!(
        "{}\n{}\n{}",
        header_json(ID_1, 1, 1),
        msg_json("user", "committed"),
        msg_json("assistant", "uncommitted no lf")
    )
    .into_bytes();
    let p = write_raw_session(&tmp.path, ID_1, &raw_valid_no_lf);
    let page_a = store.read_messages_page(ID_1, 0, 10).unwrap();
    assert_eq!(page_a.raw_messages.len(), 2);
    assert!(page_a.raw_messages[1].contains("uncommitted no lf"));
    assert_eq!(std::fs::read(&p).unwrap(), raw_valid_no_lf);

    // (b) 截断半行（无 LF） -> 跳过
    let prefix = format!(
        "{}\n{}\n",
        header_json(ID_1, 1, 1),
        msg_json("user", "committed")
    );
    for torn in [
        b"{\"role\":\"assistant\",\"content\":\"cut".as_slice(),
        b"{\"role\":\"assistant\",\"content\":\"\xe4\xb8".as_slice(),
    ] {
        let mut raw = prefix.as_bytes().to_vec();
        raw.extend_from_slice(torn);
        let p = write_raw_session(&tmp.path, ID_1, &raw);
        let page = store.read_messages_page(ID_1, 0, 10).unwrap();
        assert_eq!(page.raw_messages.len(), 1);
        assert_eq!(std::fs::read(&p).unwrap(), raw);
    }

    // (c) 空白行、完整的无效 JSON 及完整但非法的消息 DTO -> 全部硬报错。
    for bad in ["\n", "   \n", "\t  \n", "{bad}", r#"{"role":""}"#] {
        let raw_bad = format!(
            "{}\n{}\n{}",
            header_json(ID_1, 1, 1),
            msg_json("user", "committed"),
            bad
        )
        .into_bytes();
        let p = write_raw_session(&tmp.path, ID_1, &raw_bad);
        assert!(
            matches!(
                store.read_messages_page(ID_1, 0, 10),
                Err(SessionError::CorruptTail { line: 3, .. })
            ),
            "bad={bad:?}"
        );
        assert!(matches!(
            store.load(ID_1),
            Err(SessionError::CorruptTail { line: 3, .. })
        ));
        assert_eq!(std::fs::read(&p).unwrap(), raw_bad);

        // open_for_resume 清理空白坏行尾段并保留已提交前缀
        let res = store.open_for_resume(ID_1).unwrap();
        assert_eq!(
            res.warnings,
            vec![LoadWarning::UncommittedTailTruncated {
                complete_lines: 0,
                had_corrupt_or_truncated_tail: true,
            }]
        );
        drop(res);
    }

    // 也验证 SessionWriter 真实追加后加坏行再用 open_for_resume 截断的正常流程
    let sess = Session::new_at("deepseek-chat", "/repo", "", false, false, 1_768_991_445).unwrap();
    let id2 = sess.id.clone();
    let mut w = store.create(sess).unwrap();
    w.append_message(user_msg("ok")).unwrap();
    w.save_atomic_at(1_768_991_500).unwrap();
    drop(w);
    let p2 = tmp.path.join(format!("{id2}.jsonl"));
    let mut raw2 = std::fs::read(&p2).unwrap();
    raw2.extend_from_slice(b"   \n");
    std::fs::write(&p2, &raw2).unwrap();
    let r2 = store.open_for_resume(&id2).unwrap();
    assert_eq!(r2.writer.session().messages.len(), 1);
}
