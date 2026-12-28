use crate::{Agent, Event};
use arbitrate_tools::cancel::CancelSignal;

use super::{TurnResult, Worker};

/// Runs each goal step with the same agent and drains its entire event stream.
pub struct AgentWorker<'agent> {
    agent: &'agent Agent,
}

impl<'agent> AgentWorker<'agent> {
    pub fn new(agent: &'agent Agent) -> Self {
        Self { agent }
    }
}

impl Worker for AgentWorker<'_> {
    async fn run_turn(&self, directive: &str, cancel: &CancelSignal) -> Result<TurnResult, String> {
        let mut events = self.agent.prompt(directive, cancel.clone())?;
        let mut result = TurnResult::default();
        let mut first_error = None;
        while let Some(event) = events.recv().await {
            match event {
                Event::MessageEnd { message }
                    if message.role == "assistant" && !message.content.is_empty() =>
                {
                    result.text = message.content;
                }
                Event::TurnEnd {
                    tool_calls, usage, ..
                } => {
                    result.tool_calls = result.tool_calls.saturating_add(tool_calls);
                    result.tokens = result.tokens.saturating_add(usage.total_tokens);
                }
                Event::ErrorEvent { err } if first_error.is_none() => first_error = Some(err),
                _ => {}
            }
        }
        self.agent.wait_idle().await;
        if let Some(error) = first_error {
            Err(error)
        } else if cancel.is_cancelled() {
            Err("goal worker canceled".into())
        } else {
            Ok(result)
        }
    }
}
