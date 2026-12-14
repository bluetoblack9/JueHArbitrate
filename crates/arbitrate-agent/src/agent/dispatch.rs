use super::*;
use crate::TOOL_ERROR_PREFIX;
use arbitrate_core::types::ToolCall;
use arbitrate_tools::{
    cancel::ExecContext,
    registry::{StreamDelta, ToolError},
};
use tokio::task::JoinSet;

impl Run {
    pub(super) async fn dispatch(&self, calls: &[ToolCall]) {
        let batch = Arc::new(Batch {
            session: self.cfg.tools.clone(),
            tx: self.tx.clone(),
            cancel: self.cancel.clone(),
            hooks: self.cfg.hooks.clone(),
            shared: self.shared.clone(),
        });
        let mut results = vec![None; calls.len()];
        let mut reads = JoinSet::new();
        let mut serial = vec![];
        for (i, c) in calls.iter().enumerate() {
            let parallel = calls.len() > 1
                && batch
                    .session
                    .as_ref()
                    .and_then(|s| s.tools.registry().meta(&c.name))
                    .is_some_and(|m| m.is_read_only);
            if parallel {
                let b = batch.clone();
                let call = c.clone();
                reads.spawn(async move { (i, b.one(&call).await) });
            } else {
                serial.push(i)
            }
        }
        for i in serial {
            results[i] = Some(batch.one(&calls[i]).await);
        }
        while let Some(result) = reads.join_next().await {
            if let Ok((i, msg)) = result {
                results[i] = Some(msg);
            }
        }
        for (call, result) in calls.iter().zip(results) {
            let msg = match result {
                Some(m) => m,
                None => {
                    batch
                        .finish(
                            call,
                            Err(ToolError::Execution("tool task aborted".into())),
                            false,
                        )
                        .await
                }
            };
            self.send(Event::MessageStart {
                message: msg.clone(),
            })
            .await;
            self.shared
                .transcript
                .lock()
                .unwrap()
                .messages
                .push(msg.clone());
            self.send(Event::MessageEnd { message: msg }).await;
        }
    }
}
struct Batch {
    session: Option<ToolSession>,
    tx: Output,
    cancel: CancelSignal,
    hooks: hooks::Registry,
    shared: Arc<Shared>,
}
type Outcome = Result<String, ToolError>;
impl Batch {
    async fn one(&self, c: &ToolCall) -> Message {
        let _ = self
            .tx
            .send(Event::ToolExecStart {
                call_id: c.id.clone(),
                name: c.name.clone(),
                args: c.arguments.clone(),
            })
            .await;
        let mut denied = false;
        let outcome = self.invoke(c, &mut denied).await;
        self.finish(c, outcome, denied).await
    }
    async fn invoke(&self, c: &ToolCall, denied: &mut bool) -> Outcome {
        if self.cancel.is_cancelled() {
            return Err(ToolError::Cancelled(c.name.clone()));
        }
        let Some(session) = &self.session else {
            return Err(ToolError::Execution(format!(
                "agent: no tools registered; LLM requested {:?}",
                c.name
            )));
        };
        let registry = session.tools.registry();
        let meta = registry
            .meta(&c.name)
            .ok_or_else(|| ToolError::UnknownTool {
                name: c.name.clone(),
                known: registry.names(),
            })?;
        let original = if c.arguments.is_empty() {
            "{}"
        } else {
            &c.arguments
        };
        let input = hooks::PreToolUseIn {
            call_id: &c.id,
            name: &c.name,
            args: original,
        };
        let pre = self
            .hooks
            .apply_pre_tool_use(input, Some(&self.cancel))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        *denied = !pre.deny.is_empty();
        let args = if *denied {
            original
        } else {
            pre.args.as_deref().unwrap_or(original)
        };
        let result = if *denied {
            Ok(pre.deny)
        } else if self.cancel.is_cancelled() {
            Err(ToolError::Cancelled(c.name.clone()))
        } else {
            let ctx = ExecContext::with_cancel(session.bridge.policy.clone(), self.cancel.clone());
            let is_plan = matches!(c.name.as_str(), "propose" | "plan");
            if is_plan {
                session.bridge.begin();
            }
            let result = if meta.supports_streaming {
                self.streaming(session.tools.clone(), ctx, c, args).await
            } else {
                registry.dispatch(&ctx, &c.name, args).await
            };
            if is_plan {
                for e in session.bridge.drain() {
                    let _ = self.tx.send(e).await;
                }
            }
            result
        };
        let post = hooks::PostToolUseEvent {
            call_id: c.id.clone(),
            name: c.name.clone(),
            args: args.into(),
            result: result.as_ref().cloned().unwrap_or_default(),
            error: result.as_ref().err().map(ToString::to_string),
        };
        let failures = self
            .hooks
            .notify_post_tool_use(&post, Some(&self.cancel))
            .await;
        self.shared.warnings.lock().unwrap().extend(failures);
        result
    }
    async fn streaming(
        &self,
        tools: Arc<SessionTools>,
        ctx: ExecContext,
        c: &ToolCall,
        args: &str,
    ) -> Outcome {
        let (name, id, args) = (c.name.clone(), c.id.clone(), args.to_owned());
        let tx = self.tx.clone();
        let cancel = self.cancel.clone();
        // The synchronous callback may wait for capacity only on this blocking worker.
        tokio::task::spawn_blocking(move || {
            let handle = tokio::runtime::Handle::current();
            let mut push = |d: StreamDelta| {
                let cancelled = || ToolError::Cancelled(name.clone());
                if cancel.is_cancelled() {
                    return Err(cancelled());
                }
                let event = Event::ToolDelta {
                    call_id: id.clone(),
                    name: name.clone(),
                    delta: d.delta,
                    reasoning: d.reasoning,
                };
                match tx.sender.try_send(event) {
                    Ok(()) => Ok(()),
                    Err(mpsc::error::TrySendError::Closed(_)) => Err(cancelled()),
                    Err(mpsc::error::TrySendError::Full(event)) => {
                        // Wait for this single send before accepting another delta.
                        let (ack, wait) = std::sync::mpsc::sync_channel(1);
                        let tx = tx.clone();
                        let signal = cancel.clone();
                        handle.spawn(async move {
                            tokio::select! {
                                biased;
                                _ = signal.cancelled() => {}
                                result = tx.send(event) => {
                                    if result.is_ok() { let _ = ack.send(()); }
                                }
                            }
                        });
                        wait.recv().map_err(|_| cancelled())
                    }
                }
            };
            handle.block_on(
                tools
                    .registry()
                    .dispatch_stream(&ctx, &name, &args, &mut push),
            )
        })
        .await
        .map_err(|e| ToolError::Execution(e.to_string()))?
    }
    async fn finish(&self, c: &ToolCall, outcome: Outcome, denied: bool) -> Message {
        let (result, err, content) = match outcome {
            Ok(text) => {
                let content = if text.is_empty() {
                    "(no output)".into()
                } else if denied
                    && matches!(c.name.as_str(), "propose" | "plan")
                    && text.starts_with("[plan:")
                {
                    format!("pre_tool denied: {text}")
                } else {
                    text.clone()
                };
                (text, None, content)
            }
            Err(error) => {
                let text = error.to_string();
                let content = format!("{TOOL_ERROR_PREFIX}{text}");
                if error.is_denied() {
                    (text, None, content)
                } else {
                    (String::new(), Some(text), content)
                }
            }
        };
        let _ = self
            .tx
            .send(Event::ToolExecEnd {
                call_id: c.id.clone(),
                name: c.name.clone(),
                args: c.arguments.clone(),
                result,
                err,
            })
            .await;
        Message {
            name: c.name.clone(),
            tool_call_id: c.id.clone(),
            ..message("tool", content)
        }
    }
}
