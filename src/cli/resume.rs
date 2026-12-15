use arbitrate_agent::session::Storage;
use arbitrate_core::types::Message;
use arbitrate_state::session::{EMPTY_TOOL_CONTENT_PLACEHOLDER, LoadWarning, Session, Store};
use arbitrate_tools::tools::plan::{reconstruct_workflow, repair_final_plan_batch};

pub fn resume(store: &Store, id: &str, save: bool) -> Result<(Storage, Vec<String>), String> {
    if save {
        let outcome = store
            .open_for_resume(id)
            .map_err(|error| error.to_string())?;
        let mut writer = outcome.writer;
        let mut warnings = tail_warnings(id, outcome.warnings);
        if let Some(messages) = repaired_history(writer.session())? {
            warnings.push(repair_warning(
                id,
                writer.session().messages.len(),
                messages.len(),
            ));
            writer
                .replace_committed_messages(messages)
                .map_err(|error| error.to_string())?;
            writer.save_atomic().map_err(|error| error.to_string())?;
        }
        Ok((Storage::Save(writer), warnings))
    } else {
        let outcome = store
            .load_committed_prefix_readonly(id)
            .map_err(|error| error.to_string())?;
        let mut session = outcome.session;
        let mut warnings = tail_warnings(id, outcome.warnings);
        if let Some(messages) = repaired_history(&session)? {
            warnings.push(repair_warning(id, session.messages.len(), messages.len()));
            session.committed_message_count = messages.len();
            session.messages = messages;
        }
        Ok((Storage::Memory(Some(session)), warnings))
    }
}

fn repaired_history(session: &Session) -> Result<Option<Vec<Message>>, String> {
    let original = reconstruct_workflow(&session.messages);
    let mut candidate = session.clone();
    if repair_final_plan_batch(&mut candidate.messages) {
        for message in &mut candidate.messages {
            if message.role == "tool" && message.content.is_empty() {
                message.content = EMPTY_TOOL_CONTENT_PLACEHOLDER.into();
            }
        }
    } else {
        candidate.repair();
    }
    if reconstruct_workflow(&candidate.messages) != original {
        return Err(format!(
            "session {}: repair would change the recovered plan",
            session.id
        ));
    }
    Ok((session.messages != candidate.messages).then_some(candidate.messages))
}

fn repair_warning(id: &str, before: usize, after: usize) -> String {
    let removed = before - after;
    if removed == 0 {
        format!("session {id}: repaired tool history")
    } else {
        format!(
            "session {id}: repaired {removed} trailing message(s) with orphan tool_calls — re-ask your last question if needed"
        )
    }
}

fn tail_warnings(id: &str, warnings: Vec<LoadWarning>) -> Vec<String> {
    warnings
        .into_iter()
        .map(|warning| {
            let (action, complete_lines, corrupt) = match warning {
                LoadWarning::UncommittedTailIgnored { complete_lines } => {
                    ("ignored", complete_lines, false)
                }
                LoadWarning::UncommittedTailSkippedReadonly {
                    complete_lines,
                    had_corrupt_or_truncated_tail,
                } => ("skipped", complete_lines, had_corrupt_or_truncated_tail),
                LoadWarning::UncommittedTailTruncated {
                    complete_lines,
                    had_corrupt_or_truncated_tail,
                } => ("truncated", complete_lines, had_corrupt_or_truncated_tail),
            };
            let tail = if corrupt {
                " and corrupt or truncated data"
            } else {
                ""
            };
            format!(
                "session {id}: {action} uncommitted tail ({complete_lines} complete line(s){tail})"
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::resume;
    use arbitrate_agent::session::Storage;
    use arbitrate_core::types::{Message, ToolCall};
    use arbitrate_state::session::{Session, Store};

    fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            kind: "function".into(),
            name: name.into(),
            arguments: arguments.into(),
            ..Default::default()
        }
    }

    fn answer(id: &str, name: &str, content: &str) -> Message {
        Message {
            role: "tool".into(),
            name: name.into(),
            tool_call_id: id.into(),
            content: content.into(),
            ..Default::default()
        }
    }

    fn assistant(tool_calls: Vec<ToolCall>) -> Message {
        Message {
            role: "assistant".into(),
            tool_calls,
            ..Default::default()
        }
    }

    #[test]
    fn repair_keeps_original_plan_pair_and_removes_ambiguous_calls() {
        let dir = std::env::temp_dir().join(Session::new("", "", "", false, false).unwrap().id);
        let store = Store::at(&dir).unwrap();
        let session = Session::new("model", "project", "", false, false).unwrap();
        let id = session.id.clone();
        let mut writer = store.create(session).unwrap();
        let approved = answer("approve", "propose", "[plan: approved]");
        let ambiguous = answer("collision", "propose", "[plan: cancelled]");
        let args = r#"{"steps":["first","second"]}"#;
        for message in [
            assistant(vec![
                call("approve", "propose", args),
                call("collision", "propose", ""),
                call("collision", "read", ""),
                call("pending", "read", ""),
            ]),
            approved.clone(),
            ambiguous,
            answer("approve", "propose", "[plan: cancelled]"),
        ] {
            writer.append_message(message).unwrap();
        }
        writer.save_atomic().unwrap();
        let path = writer.path().to_owned();
        let disk_before = std::fs::read(&path).unwrap();
        drop(writer);
        let expected = vec![assistant(vec![call("approve", "propose", args)]), approved];

        let (Storage::Memory(Some(session)), warnings) = resume(&store, &id, false).unwrap() else {
            panic!("read-only recovery must return memory storage");
        };
        assert_eq!(session.messages, expected);
        assert_eq!(session.committed_message_count, 2);
        assert_eq!(warnings.len(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), disk_before);

        let (Storage::Save(writer), warnings) = resume(&store, &id, true).unwrap() else {
            panic!("persistent recovery must return a locked writer");
        };
        assert_eq!(warnings.len(), 1);
        assert_eq!(writer.session().messages, expected);
        assert_eq!(writer.session().committed_message_count, 2);
        assert!(store.open_for_resume(&id).is_err());
        drop(writer);
        let (storage, warnings) = resume(&store, &id, true).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(store.load(&id).unwrap().session.messages, expected);
        drop(storage);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
