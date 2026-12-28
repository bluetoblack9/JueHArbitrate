use arbitrate_core::types::Message;
use arbitrate_deepseek::{Client, wire::ChatRequest};
use arbitrate_tools::cancel::CancelSignal;
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::watch;

use super::{Judge, TurnResult, Verdict};

const SYSTEM: &str = r#"You are a STRICT completion judge for an autonomous coding loop.
Given a GOAL CONDITION and the latest turn's work, decide whether the condition
is now FULLY satisfied.

Output ONLY a JSON object, no prose and no code fences:
{"met": <true|false>, "reason": "<one sentence>", "hint": "<next step if not met, else empty>"}

Rules:
- Be conservative: set met=true ONLY if the condition is clearly, fully satisfied.
- If you can't tell, met=false.
- "hint" should be a concrete next action when met=false; empty string when met=true."#;

/// Evaluates one round outside the worker's conversation and token accounting.
#[derive(Clone)]
pub struct DeepSeekJudge {
    client: Arc<Client>,
    model: String,
}

impl DeepSeekJudge {
    pub fn new(client: Arc<Client>, model: String) -> Self {
        Self { client, model }
    }
}

impl Judge for DeepSeekJudge {
    async fn judge(
        &self,
        condition: &str,
        last: &TurnResult,
        cancel: &CancelSignal,
    ) -> Result<Verdict, String> {
        let work = match last.text.trim() {
            "" => "(the latest turn produced no text output)",
            work => work,
        };
        let request = ChatRequest {
            model: self.model.clone(),
            messages: vec![
                Message {
                    role: "system".into(),
                    content: SYSTEM.into(),
                    ..Message::default()
                },
                Message {
                    role: "user".into(),
                    content: format!(
                        "GOAL CONDITION:\n{condition}\n\nLATEST TURN'S WORK (tools run this turn: {}):\n{work}",
                        last.tool_calls,
                    ),
                    ..Message::default()
                },
            ],
            ..ChatRequest::default()
        };
        let (_keep_open, mut watch) = watch::channel(false);
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("judge request canceled".into()),
            response = self.client.chat(&request, &mut watch) => response.map_err(|error| error.to_string())?,
        };
        let choice = response
            .choices
            .first()
            .ok_or("judge returned no choices")?;
        parse_verdict(&choice.message.content)
    }
}

#[derive(Deserialize)]
struct RawVerdict {
    met: Option<bool>,
    reason: Option<String>,
    hint: Option<String>,
}

fn parse_verdict(content: &str) -> Result<Verdict, String> {
    let object = match content.find('{').zip(content.rfind('}')) {
        Some((start, end)) if start < end => &content[start..=end],
        _ => return Err("judge reply has no JSON object".into()),
    };
    let verdict: RawVerdict = serde_json::from_str(object)
        .map_err(|error| format!("judge reply not valid JSON: {error}"))?;
    Ok(Verdict {
        met: verdict.met.unwrap_or_default(),
        reason: verdict.reason.unwrap_or_default().trim().into(),
        hint: verdict.hint.unwrap_or_default().trim().into(),
    })
}
