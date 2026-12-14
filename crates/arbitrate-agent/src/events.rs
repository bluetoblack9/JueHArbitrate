use arbitrate_core::types::{Message, Usage};
use arbitrate_tools::tools::plan::Step;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    AgentStart,
    AgentEnd {
        turns: usize,
        tool_calls: usize,
        usage: Usage,
    },
    TurnStart {
        index: usize,
    },
    TurnEnd {
        index: usize,
        tool_calls: usize,
        usage: Usage,
    },
    MessageStart {
        message: Message,
    },
    MessageDelta {
        delta: String,
        reasoning: bool,
    },
    MessageEnd {
        message: Message,
    },
    ToolExecStart {
        call_id: String,
        name: String,
        args: String,
    },
    ToolDelta {
        call_id: String,
        name: String,
        delta: String,
        reasoning: bool,
    },
    ToolExecEnd {
        call_id: String,
        name: String,
        args: String,
        result: String,
        err: Option<String>,
    },
    ErrorEvent {
        err: String,
    },
    PlanProposalApproved {
        steps: Vec<String>,
    },
    PlanProposalAdjustRequested {
        feedback: String,
    },
    PlanProposalCancelled,
    PlanStepUpdated {
        steps: Vec<Step>,
        current_idx: isize,
    },
}
