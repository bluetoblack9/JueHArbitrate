//! Shared HTTP and SSE projection of a folded subagent row.

use std::borrow::Cow;

use arbitrate_state::{
    atomic::format_rfc3339_utc,
    subagents::{ListFilter, Status, Subagent, SubagentStore, Tokens},
};
use http::StatusCode;
use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
pub(super) struct PanelRow<'a> {
    sub_sid: &'a str,
    parent_sid: &'a str,
    parent_turn: u64,
    #[serde(rename = "type")]
    agent_type: &'a str,
    description: &'a str,
    status: Status,
    started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree_path: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resumed_from: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    background: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notified: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<Tokens>,
}

impl<'a> PanelRow<'a> {
    pub(super) fn from_row(row: &'a Subagent) -> Result<Self, String> {
        Ok(Self {
            sub_sid: &row.sub_sid,
            parent_sid: &row.parent_sid,
            parent_turn: row.parent_turn,
            agent_type: &row.agent_type,
            description: &row.description,
            status: row.status,
            started_at: timestamp(row.started_at)?,
            ended_at: row.ended_at.map(timestamp).transpose()?,
            worktree_path: row
                .worktree_path
                .as_deref()
                .filter(|path| !path.as_os_str().is_empty())
                .map(|path| path.to_string_lossy()),
            resumed_from: nonempty(row.resumed_from.as_deref()),
            background: row.background.then_some(true),
            notified: row.notified.then_some(true),
            reason: nonempty(row.reason.as_deref()),
            tokens: row.tokens.filter(|tokens| *tokens != Tokens::default()),
        })
    }
}

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.is_empty())
}

fn timestamp(seconds: i64) -> Result<String, String> {
    let formatted = format_rfc3339_utc(seconds);
    if formatted.starts_with("Unix seconds: ") {
        return Err(format!("timestamp outside RFC3339 year range: {seconds}"));
    }
    Ok(formatted)
}

#[derive(Serialize)]
struct Detail<'a> {
    sub: PanelRow<'a>,
    last_assistant: String,
}

pub(super) fn query(
    store: &SubagentStore,
    parent: &str,
    sub: &str,
) -> Result<Value, (StatusCode, String)> {
    let filter = ListFilter {
        parent_sid: (sub.is_empty() && !parent.is_empty()).then(|| parent.to_owned()),
        status: None,
    };
    let rows = store.list_project(&filter).map_err(internal)?.subagents;
    if sub.is_empty() {
        let panel_rows = rows
            .iter()
            .map(PanelRow::from_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        return serde_json::to_value(panel_rows).map_err(internal);
    }

    let row = rows
        .iter()
        .find(|row| row.sub_sid == sub)
        .ok_or_else(|| (StatusCode::NOT_FOUND, format!("subagent {sub} not found")))?;
    let last_assistant = store
        .last_assistant(&row.parent_sid, &row.sub_sid)
        .map_err(internal)?
        .unwrap_or_default();
    serde_json::to_value(Detail {
        sub: PanelRow::from_row(row).map_err(internal)?,
        last_assistant,
    })
    .map_err(internal)
}

fn internal(error: impl ToString) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}
