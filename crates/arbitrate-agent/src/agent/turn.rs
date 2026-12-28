use super::*;
use arbitrate_core::types::ToolCall;
use arbitrate_deepseek::{self as deep, StreamEvent};
use arbitrate_llm as llm;
use std::collections::{BTreeMap, HashSet};

#[derive(Default)]
pub(super) struct Response {
    pub message: Message,
    pub usage: Usage,
    pub finish: String,
    started: bool,
    transport_timeout: bool,
}

enum RequestError {
    Provider(llm::ProviderError),
    DeepSeek(deep::Error),
}

impl RequestError {
    fn is_timeout(&self) -> bool {
        match self {
            Self::Provider(error) => {
                matches!(error, llm::ProviderError::Transport(source) if source.is_timeout())
            }
            Self::DeepSeek(error) => error.is_timeout(),
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Provider(error) => error.to_string(),
            Self::DeepSeek(error) => error.to_string(),
        }
    }
}
impl Response {
    async fn start(&mut self, run: &Run) {
        if !self.started {
            self.started = true;
            run.send(Event::MessageStart {
                message: self.message.clone(),
            })
            .await;
        }
    }
    async fn delta(&mut self, run: &Run, delta: String, reasoning: bool) {
        self.start(run).await;
        if reasoning {
            self.message.reasoning_content.push_str(&delta)
        } else {
            self.message.content.push_str(&delta)
        }
        run.send(Event::MessageDelta { delta, reasoning }).await;
    }
    fn retry(&self) -> bool {
        (!self.started && matches!(self.finish.as_str(), "" | "stop"))
            || (!self.message.tool_calls.is_empty()
                && (self.finish.starts_with("stream_error:")
                    || self.finish.starts_with("decode_error:")))
    }
    fn validate(&self) -> Result<(), String> {
        let calls = &self.message.tool_calls;
        if calls.is_empty() {
            if self.message.content.is_empty() {
                return Err(
                    "agent: model returned an empty response (no content and no tool calls)".into(),
                );
            }
        } else {
            if self.finish != "tool_calls" {
                return Err(format!(
                    "agent: refusing to commit {} calls with finish_reason={:?}",
                    calls.len(),
                    self.finish
                ));
            }
            let mut ids = HashSet::new();
            if calls
                .iter()
                .any(|c| c.name.is_empty() || c.id.is_empty() || !ids.insert(&c.id))
            {
                return Err("agent: tool calls need non-empty names and unambiguous IDs".into());
            }
        }
        Ok(())
    }
}
fn merge(calls: &mut BTreeMap<usize, ToolCall>, part: ToolCall) {
    let call = calls
        .entry(part.index.unwrap_or(0))
        .or_insert_with(|| ToolCall {
            kind: "function".into(),
            ..Default::default()
        });
    if !part.id.is_empty() {
        call.id = part.id;
    }
    if !part.kind.is_empty() {
        call.kind = part.kind;
    }
    if !part.name.is_empty() {
        call.name = part.name;
    }
    call.arguments.push_str(&part.arguments);
}

impl Run {
    fn prepare_messages(&self, history: &[Message], frontier: Option<&Frontier>) -> Vec<Message> {
        let mut messages = history.to_vec();
        if self.cfg.suggest
            && !self
                .cfg
                .sink
                .as_ref()
                .is_some_and(|sink| sink.goal_active())
            && let Some(f) = frontier
        {
            let mut view = history[..f.start].to_vec();
            view.push(message("user", f.text.clone()));
            let calibrated = crate::suggester::inject_calibration(&view);
            if calibrated.len() > view.len() {
                messages.insert(messages.len() - 1, calibrated[f.start].clone());
            }
        }
        deep::strip_reasoning_content(&messages)
    }
    pub(super) async fn request(
        &self,
        history: &[Message],
        frontier: Option<&Frontier>,
    ) -> Result<Option<Response>, String> {
        let (stop, rx) = watch::channel(false);
        let messages = self.prepare_messages(history, frontier);
        let report_timeout = || {
            if let Some(sink) = &self.cfg.sink {
                sink.timed_out();
            }
        };
        for attempt in 0..=1 {
            let response = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => {
                    stop.send_replace(true);
                    return Ok(None);
                }
                result = self.stream(&messages, rx.clone()) => match result {
                    Ok(response) => response,
                    Err(_) if self.cancel.is_cancelled() => {
                        stop.send_replace(true);
                        return Ok(None);
                    }
                    Err(err) => {
                        if err.is_timeout() {
                            report_timeout();
                        }
                        return Err(err.message());
                    }
                },
            };
            if self.cancel.is_cancelled() {
                return Ok(None);
            }
            if attempt == 0 && response.retry() {
                tokio::select! {biased;_=self.cancel.cancelled()=>return Ok(None),_=tokio::time::sleep(self.cfg.retry_backoff)=>{}}
                continue;
            }
            if response.transport_timeout {
                report_timeout();
                return Err(response.finish);
            }
            response.validate()?;
            return Ok(Some(response));
        }
        unreachable!()
    }
    async fn stream(
        &self,
        messages: &[Message],
        mut cancel: watch::Receiver<bool>,
    ) -> Result<Response, RequestError> {
        let mut out = Response {
            message: message("assistant", String::new()),
            ..Default::default()
        };
        match &self.cfg.lane {
            Lane::Provider(provider) => {
                let req = self.cfg.generic_request(messages, true);
                let mut stream = provider
                    .chat_stream(&req, cancel)
                    .await
                    .map_err(RequestError::Provider)?;
                while let Some(event) = stream.recv().await {
                    match event {
                        llm::Event::TextDelta(d) => out.delta(self, d, false).await,
                        llm::Event::ToolCallDone(c) => {
                            out.start(self).await;
                            out.message.tool_calls.push(ToolCall {
                                index: None,
                                id: c.id,
                                kind: "function".into(),
                                name: c.name,
                                arguments: c.arguments,
                            });
                        }
                        llm::Event::TurnDone(t) => {
                            out.usage = crate::translate::usage(&t);
                            out.finish = t.finish_reason;
                            break;
                        }
                        llm::Event::ErrorEvent(error) => return Err(RequestError::Provider(error)),
                    }
                }
            }
            Lane::DeepSeek(client) => {
                let images = if deep::is_vision_model(&self.cfg.model) {
                    deep::resolve_images(
                        messages,
                        self.cfg
                            .image_loader
                            .as_deref()
                            .map(|load| load as &deep::ImageLoader<'_>),
                    )
                } else {
                    deep::without_images(messages)
                };
                let resolved = deep::resolve_files_owned(
                    &images,
                    self.cfg.file_resolver.as_deref(),
                    &mut cancel,
                )
                .await;
                let (mut stream, mut timeout) = client
                    .chat_stream_with_timeout(&self.cfg.deep_request(resolved), cancel)
                    .await
                    .map_err(RequestError::DeepSeek)?;
                let mut pending = BTreeMap::new();
                while let Some(event) = stream.recv().await {
                    match event {
                        StreamEvent::Delta(d) => out.delta(self, d, false).await,
                        StreamEvent::ReasoningDelta(d) => out.delta(self, d, true).await,
                        StreamEvent::ToolCallDelta(c) => {
                            out.start(self).await;
                            merge(&mut pending, c);
                        }
                        StreamEvent::Done {
                            usage,
                            finish_reason,
                        } => {
                            out.usage = usage;
                            out.finish = finish_reason;
                            out.transport_timeout = timeout.try_recv().is_ok();
                            break;
                        }
                    }
                }
                if matches!(out.finish.as_str(), "refusal" | "content_filter") {
                    out.message.content.clear();
                    out.delta(self, "[safety: 拒答（safety_check 命中）]".into(), false)
                        .await;
                } else {
                    out.message.tool_calls = pending.into_values().collect();
                }
            }
        }
        Ok(out)
    }
}
