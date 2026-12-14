//! Internal Agent event kinds and field names shared by fixture and runtime tests.

pub const KINDS: [&str; 15] = [
    "AgentStart",
    "AgentEnd",
    "TurnStart",
    "TurnEnd",
    "MessageStart",
    "MessageDelta",
    "MessageEnd",
    "ToolExecStart",
    "ToolDelta",
    "ToolExecEnd",
    "ErrorEvent",
    "PlanProposalApproved",
    "PlanProposalAdjustRequested",
    "PlanProposalCancelled",
    "PlanStepUpdated",
];

pub fn required_fields(kind: &str) -> &'static [&'static str] {
    match kind {
        "TurnStart" | "TurnEnd" => &["index"],
        "MessageDelta" => &["delta", "reasoning"],
        "ToolExecStart" | "ToolExecEnd" => &["call_id", "name"],
        "PlanProposalApproved" => &["steps"],
        "PlanStepUpdated" => &["steps", "current_idx"],
        _ => &[],
    }
}

pub const SCENARIOS: [(&str, &str); 4] = [
    (
        "plain-text",
        include_str!("../fixtures/events/plain-text.jsonl"),
    ),
    (
        "tool-call",
        include_str!("../fixtures/events/tool-call.jsonl"),
    ),
    (
        "permission-denied",
        include_str!("../fixtures/events/permission-denied.jsonl"),
    ),
    ("plan", include_str!("../fixtures/events/plan.jsonl")),
];
