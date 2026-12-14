use super::*;
use arbitrate_deepseek as deep;
use arbitrate_llm as llm;

const BRIEFING: &str = "Summarise the conversation so far into a compact briefing that lets a fresh assistant pick up where we left off:
- The user's overall goal and any constraints they mentioned.
- Key files, commands, or decisions made — name them explicitly.
- Outstanding questions or next steps.
Keep it under ~400 words. Bullet points where they help. Do not narrate that you are summarising; output only the briefing.";

impl std::fmt::Display for SummaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for SummaryError {}
fn failure(err: impl ToString) -> SummaryError {
    SummaryError {
        message: err.to_string(),
        usage: Usage::default(),
    }
}
impl Agent {
    pub async fn summarise(&self, cancel: &CancelSignal) -> Result<(String, Usage), SummaryError> {
        self.idle().map_err(failure)?;
        let mut messages = deep::strip_reasoning_content(&self.messages());
        messages.push(message("user", BRIEFING.into()));
        let (tx, mut rx) = watch::channel(false);
        let request = async {
            match &self.cfg.lane {
                Lane::DeepSeek(client) => {
                    let req = deep::wire::ChatRequest {
                        model: self.cfg.model.clone(),
                        messages: deep::without_files(&deep::without_images(&messages)),
                        max_tokens: self.cfg.token_limit(),
                        ..Default::default()
                    };
                    let response = client.chat(&req, &mut rx).await.map_err(failure)?;
                    let Some(choice) = response.choices.into_iter().next() else {
                        return Err(SummaryError {
                            message: "agent: summarise returned no choices".into(),
                            usage: response.usage,
                        });
                    };
                    Ok((choice.message.content, response.usage))
                }
                Lane::Provider(provider) => {
                    let req = self.cfg.generic_request(&messages, false);
                    let mut events = provider.chat_stream(&req, rx).await.map_err(failure)?;
                    let mut text = String::new();
                    let mut usage = Usage::default();
                    while let Some(e) = events.recv().await {
                        match e {
                            llm::Event::TextDelta(d) => text.push_str(&d),
                            llm::Event::ToolCallDone(_) => {}
                            llm::Event::TurnDone(t) => {
                                usage = crate::translate::usage(&t);
                                break;
                            }
                            llm::Event::ErrorEvent(e) => return Err(failure(e)),
                        }
                    }
                    Ok((text, usage))
                }
            }
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                tx.send_replace(true);
                Err(failure("cancelled"))
            }
            result = request => match result {
                Err(_) if cancel.is_cancelled() => {
                    tx.send_replace(true);
                    Err(failure("cancelled"))
                }
                other => other,
            },
        }
    }
}
