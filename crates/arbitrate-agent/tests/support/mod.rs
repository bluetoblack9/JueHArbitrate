#![allow(dead_code)]
use arbitrate_agent::{Agent, AgentConfig, Lane};
use arbitrate_core::types::Message;
use arbitrate_llm::{ChatRequest, Event, Provider, ProviderFuture, TurnDone};
use arbitrate_tools::cancel::CancelSource;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::{mpsc, watch};

pub fn msg(role: &str, content: &str) -> Message {
    Message {
        role: role.into(),
        content: content.into(),
        ..Message::default()
    }
}
#[derive(Default)]
pub struct Script {
    pub requests: Mutex<Vec<ChatRequest>>,
    pub turns: Mutex<VecDeque<Vec<Event>>>,
}
impl Script {
    pub fn new(turns: Vec<Vec<Event>>) -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(turns.into()),
            ..Self::default()
        })
    }
    pub fn config(self: &Arc<Self>) -> AgentConfig {
        let mut config = AgentConfig::new(Lane::Provider(self.clone()), "model");
        config.retry_backoff = std::time::Duration::ZERO;
        config
    }
}
impl Provider for Script {
    fn name(&self) -> &str {
        "fixture"
    }
    fn chat_stream<'a>(
        &'a self,
        r: &'a ChatRequest,
        _cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        self.requests.lock().unwrap().push(r.clone());
        let events = self.turns.lock().unwrap().pop_front();
        Box::pin(async move {
            let events = events.ok_or(arbitrate_llm::ProviderError::InvalidStream(
                "unexpected request",
            ))?;
            let (tx, rx) = mpsc::channel(4);
            tokio::spawn(async move {
                for e in events {
                    if tx.send(e).await.is_err() {
                        break;
                    }
                }
            });
            Ok(rx)
        })
    }
}
pub fn done(finish: &str) -> Event {
    Event::TurnDone(TurnDone {
        finish_reason: finish.into(),
        input_tokens: 5,
        output_tokens: 2,
        cached_input_tokens: 7,
    })
}
pub fn answer(text: &str) -> Vec<Event> {
    vec![Event::TextDelta(text.into()), done("stop")]
}
pub fn call(id: &str, name: &str, args: &str) -> Event {
    Event::ToolCallDone(arbitrate_llm::ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: args.into(),
    })
}
pub async fn run(a: &Agent, text: &str) -> Vec<arbitrate_agent::Event> {
    let (_source, cancel) = CancelSource::new();
    let mut rx = a.prompt(text, cancel).unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(e) = rx.recv().await {
            out.push(e)
        }
    })
    .await
    .unwrap();
    out
}
