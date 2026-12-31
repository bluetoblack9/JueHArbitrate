use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

use arbitrate_state::session::{DiskMessage, SessionError, validate_id};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

use super::{Assets, decode, internal, invalid, timestamp};
use crate::rpc::{CODE_SESSION_NOT_FOUND, Registry, RpcError};

pub(super) fn register(registry: &mut Registry, assets: Assets) {
    super::register(registry, "session/list", &assets, list);
    super::register(registry, "session/get", &assets, get);
    super::register(registry, "session/messages", &assets, messages);
}

#[derive(Default, Deserialize)]
pub(super) struct SidParams {
    pub(super) sid: Option<String>,
}

pub(super) fn check_sid(sid: &str) -> Result<(), RpcError> {
    if sid.is_empty() {
        return Err(invalid("sid is required"));
    }
    if sid.contains(['/', '\\', '.']) {
        return Err(invalid(format!("invalid sid {sid:?}")));
    }
    Ok(())
}

pub(super) fn validate_rust_sid(sid: &str) -> Result<(), RpcError> {
    validate_id(sid).map_err(|_| session_not_found(sid))
}

pub(super) fn session_not_found(sid: &str) -> RpcError {
    let message = if sid.is_empty() {
        "no sessions in store".into()
    } else {
        format!("session {sid:?} not found")
    };
    RpcError::with_data(CODE_SESSION_NOT_FOUND, message, json!({"sid": sid}))
}

pub(super) fn read_error(sid: &str, error: SessionError) -> RpcError {
    match error {
        SessionError::NotFound { .. } => session_not_found(sid),
        error => internal(error),
    }
}

fn list(assets: &Assets, _: Option<&RawValue>) -> Result<Value, RpcError> {
    let sessions = assets.list_sessions()?;
    let dir = assets.store()?.dir();
    let mut summaries = Vec::with_capacity(sessions.len());
    for session in sessions {
        let mut summary = json!({
            "sid": session.id,
            "title": first_user_title(&dir.join(format!("{}.jsonl", session.id))).unwrap_or_default(),
            "started_at": timestamp(session.created_at)?,
            "last_at": timestamp(session.updated_at)?,
            "turns": session.turns,
            "tool_calls": session.tool_calls,
            "model": session.model,
        });
        if !session.parent_id.is_empty() {
            summary["parent_id"] = json!(session.parent_id);
        }
        if !session.cwd.is_empty() {
            summary["cwd"] = json!(session.cwd);
        }
        summaries.push(summary);
    }
    Ok(json!({"sessions": summaries}))
}

fn first_user_title(path: &Path) -> Option<String> {
    let mut lines = BufReader::new(File::open(path).ok()?).lines();
    lines.next()?.ok()?;
    let mut scanned = 0;
    for line in lines {
        let line = line.ok()?;
        if line.trim().is_empty() {
            continue;
        }
        let message: DiskMessage = serde_json::from_str(&line).ok()?;
        scanned += 1;
        message.validate(scanned + 1).ok()?;
        if message.role == "user" {
            let first_line = message
                .content
                .split('\n')
                .next()
                .unwrap_or_default()
                .trim();
            let mut chars = first_line.chars();
            let mut title: String = chars.by_ref().take(80).collect();
            if chars.next().is_some() {
                title.push('…');
            }
            return Some(title);
        }
        if scanned == 32 {
            break;
        }
    }
    None
}

fn get(assets: &Assets, params: Option<&RawValue>) -> Result<Value, RpcError> {
    let sid = decode::<SidParams>(params)?.sid.unwrap_or_default();
    check_sid(&sid)?;
    validate_rust_sid(&sid)?;
    let header = assets
        .store()?
        .load_header(&sid)
        .map_err(|err| read_error(&sid, err))?;
    let mut result_header = serde_json::to_value(&header).map_err(internal)?;
    result_header["created_at"] = json!(timestamp(header.created_at)?);
    result_header["updated_at"] = json!(timestamp(header.updated_at)?);
    let fields = result_header
        .as_object_mut()
        .expect("session header serializes as object");
    fields.remove("committed_message_count");
    fields.remove("cumulative_cost_usd");
    Ok(json!({"header": result_header, "turns": header.turns, "cumulative_usage": header.usage}))
}

#[derive(Default, Deserialize)]
struct MessageParams {
    sid: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
}

fn messages(assets: &Assets, params: Option<&RawValue>) -> Result<Value, RpcError> {
    let params: MessageParams = decode(params)?;
    let sid = params.sid.unwrap_or_default();
    check_sid(&sid)?;
    let cursor = params.cursor.as_deref().unwrap_or_default();
    let offset = if cursor.is_empty() {
        0
    } else {
        // The wire index is a signed machine integer, even on 64-bit hosts.
        usize::try_from(cursor.parse::<isize>().map_err(invalid)?)
            .map_err(|_| invalid("cursor must be a non-negative message index"))?
    };
    let limit = params.limit.unwrap_or(50);
    if !(1..=500).contains(&limit) {
        return Err(invalid("limit must be in 1..=500"));
    }
    validate_rust_sid(&sid)?;
    let page = assets
        .store()?
        .read_messages_page(&sid, offset, limit)
        .map_err(|err| read_error(&sid, err))?;
    let messages = page
        .raw_messages
        .iter()
        .map(|line| project_message(line))
        .collect::<Result<Vec<_>, _>>()?;
    let count = messages.len();
    let mut result = json!({"messages": messages});
    if page.has_more {
        result["next_cursor"] = json!((offset + count).to_string());
    }
    Ok(result)
}

fn project_message(line: &str) -> Result<Value, RpcError> {
    let mut message: Value = serde_json::from_str(line).map_err(internal)?;
    if !message.is_object() {
        return Err(internal("session message must be an object"));
    }
    if let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) {
        for entry in calls {
            let call = entry
                .as_object_mut()
                .ok_or_else(|| internal("tool call must be an object"))?;
            let kind = call.remove("kind").unwrap_or_else(|| json!(""));
            let name = call.remove("name").unwrap_or_else(|| json!(""));
            let arguments = call.remove("arguments").unwrap_or_else(|| json!(""));
            call.insert("type".into(), kind);
            call.insert(
                "function".into(),
                json!({"name":name,"arguments":arguments}),
            );
        }
    }
    Ok(message)
}
