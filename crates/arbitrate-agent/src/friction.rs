//! Tool friction derived from the conversation transcript.

use std::collections::{BTreeMap, HashMap, HashSet};

use arbitrate_core::types::Message;
use arbitrate_tools::{permission::ERR_DENIED_PREFIX, repeatguard::canonical_args};
use serde::Serialize;

use crate::TOOL_ERROR_PREFIX;

/// Totals for assistant turns and tool calls, with friction grouped by tool name.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub turns: usize,
    pub tool_calls: usize,
    pub tools: BTreeMap<String, ToolStat>,
}

/// Calls, failed results, permission denials and repeated arguments for one tool.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct ToolStat {
    pub calls: usize,
    pub errors: usize,
    pub denied: usize,
    pub repeats: usize,
}

/// Counts calls and results in transcript order. The latest call with an ID owns its results.
pub fn fold(messages: &[Message]) -> Summary {
    let mut summary = Summary::default();
    let mut owners = HashMap::new();
    let mut seen = HashSet::new();
    for message in messages {
        match message.role.as_str() {
            "assistant" => {
                summary.turns += 1;
                summary.tool_calls += message.tool_calls.len();
                for call in &message.tool_calls {
                    let row = summary.tools.entry(call.name.clone()).or_default();
                    row.calls += 1;
                    if !seen.insert((call.name.as_str(), canonical_args(&call.arguments))) {
                        row.repeats += 1;
                    }
                    if !call.id.is_empty() {
                        owners.insert(call.id.as_str(), call.name.as_str());
                    }
                }
            }
            "tool" => {
                if let Some(name) = owners.get(message.tool_call_id.as_str())
                    && let Some(detail) = message.content.strip_prefix(TOOL_ERROR_PREFIX)
                {
                    let row = summary
                        .tools
                        .get_mut(*name)
                        .expect("call row already counted");
                    row.errors += 1;
                    if detail.starts_with(ERR_DENIED_PREFIX) {
                        row.denied += 1;
                    }
                }
            }
            _ => {}
        }
    }
    summary
}
