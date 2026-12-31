//! Serial NDJSON transport for the three stdio RPC methods.

mod codec;

use std::io;

use arbitrate_agent::{Event, session::SessionRuntime};
use arbitrate_state::session::Store;
use arbitrate_tools::cancel::CancelSignal;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use super::{
    CODE_INTERNAL_ERROR, CODE_INVALID_PARAMS, CODE_INVALID_REQUEST, CODE_METHOD_NOT_FOUND,
    CODE_PARSE_ERROR, RpcError, methods::timestamp,
};
use codec::{Request, prompt_text};

const MAX_FRAME: usize = 4 << 20;
const VERSION: &str = "2.0";

/// Serves one serial connection against a single live agent session.
pub struct StdioServer<'runtime> {
    runtime: &'runtime SessionRuntime,
    store: Option<Store>,
    yolo: bool,
    save: bool,
    latest_committed_request: Option<RequestCounts>,
}

#[derive(Clone, Copy, Default)]
struct RequestCounts {
    turns: u64,
    tool_calls: u64,
}

impl<'runtime> StdioServer<'runtime> {
    /// Binds the RPC connection to its runtime and optional read-only list source.
    pub fn new(
        runtime: &'runtime SessionRuntime,
        store: Option<Store>,
        yolo: bool,
        save: bool,
    ) -> Self {
        Self {
            runtime,
            store,
            yolo,
            save,
            latest_committed_request: None,
        }
    }

    /// Reads and flushes complete frames until EOF, cancellation, or an I/O error.
    pub async fn serve(
        &mut self,
        mut input: impl AsyncBufRead + Unpin,
        mut output: impl AsyncWrite + Unpin,
        cancel: &CancelSignal,
    ) -> io::Result<()> {
        let mut frame = Vec::with_capacity(MAX_FRAME);
        loop {
            let has_frame = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(cancelled()),
                result = read_frame(&mut input, &mut frame) => result?,
            };
            if !has_frame {
                return Ok(());
            }
            if frame.is_empty() {
                continue;
            }
            match Request::decode(&frame) {
                Ok(request) => self.dispatch(request, &mut output, cancel).await?,
                Err(error) => {
                    send(
                        &mut output,
                        response(
                            0,
                            Err(RpcError::new(
                                CODE_PARSE_ERROR,
                                format!("parse error: {error}"),
                            )),
                        ),
                        cancel,
                    )
                    .await?;
                }
            }
        }
    }

    async fn dispatch(
        &mut self,
        request: Request<'_>,
        output: &mut (impl AsyncWrite + Unpin),
        cancel: &CancelSignal,
    ) -> io::Result<()> {
        let result = if request.version != VERSION {
            Err(RpcError::new(
                CODE_INVALID_REQUEST,
                r#"jsonrpc must be "2.0""#,
            ))
        } else {
            match request.method.as_str() {
                "agent/info" => Ok(self.info()),
                "session/list" => self.session_list(),
                "agent/prompt" => return self.prompt(request, output, cancel).await,
                _ => Err(RpcError::new(
                    CODE_METHOD_NOT_FOUND,
                    format!("unknown method: {}", request.method),
                )),
            }
        };
        send(output, response(request.id, result), cancel).await
    }

    fn session_id(&self) -> Option<&str> {
        self.save.then_some(self.runtime.id.as_str())
    }

    fn info(&self) -> Value {
        let mut result = json!({
            "version": "0.9.0",
            "model": self.runtime.agent.model(),
            "yolo": self.yolo,
        });
        if let Some(id) = self.session_id() {
            result["session_id"] = json!(id);
        }
        result
    }

    fn session_list(&self) -> Result<Value, RpcError> {
        let Some(store) = &self.store else {
            return Ok(json!({"sessions": []}));
        };
        let (headers, _) = store
            .list()
            .map_err(|error| RpcError::new(CODE_INTERNAL_ERROR, error.to_string()))?;
        let sessions: Vec<_> = headers
            .into_iter()
            .map(|header| {
                let mut counts = RequestCounts {
                    turns: header.turns,
                    tool_calls: header.tool_calls,
                };
                // The stdio connection exposes the latest committed request's
                // counts for its own session. The store keeps cumulative totals.
                if Some(header.id.as_str()) == self.session_id()
                    && let Some(latest) = self.latest_committed_request
                {
                    counts = latest;
                }
                let mut entry = json!({
                    "id": header.id,
                    "model": header.model,
                    "updated_at": timestamp(header.updated_at)?,
                    "turns": counts.turns,
                    "tool_calls": counts.tool_calls,
                });
                if !header.parent_id.is_empty() {
                    entry["parent_id"] = json!(header.parent_id);
                }
                Ok(entry)
            })
            .collect::<Result<_, RpcError>>()?;
        Ok(json!({"sessions": sessions}))
    }

    async fn prompt(
        &mut self,
        request: Request<'_>,
        output: &mut (impl AsyncWrite + Unpin),
        cancel: &CancelSignal,
    ) -> io::Result<()> {
        let text = match prompt_text(request.params) {
            Ok(text) if !text.is_empty() => text,
            Ok(_) => {
                let error = RpcError::new(CODE_INVALID_PARAMS, "text is required");
                return send(output, response(request.id, Err(error)), cancel).await;
            }
            Err(error) => {
                let error = RpcError::new(CODE_INVALID_PARAMS, format!("invalid params: {error}"));
                return send(output, response(request.id, Err(error)), cancel).await;
            }
        };
        let (stop, signal) = cancel.child();
        let mut events = match self.runtime.agent.prompt(&text, signal) {
            Ok(events) => events,
            Err(error) => {
                let error = RpcError::new(CODE_INTERNAL_ERROR, error);
                return send(output, response(request.id, Err(error)), cancel).await;
            }
        };
        let mut counts = RequestCounts::default();
        let mut failure = false;
        let transport = loop {
            let event = tokio::select! {
                biased;
                () = cancel.cancelled() => break Err(cancelled()),
                event = events.recv() => event,
            };
            let Some(event) = event else {
                break Ok(());
            };
            if let Event::ErrorEvent { err } = event {
                failure = true;
                let error = RpcError::new(CODE_INTERNAL_ERROR, err);
                break send(output, response(request.id, Err(error)), cancel).await;
            }
            if let Event::TurnEnd { tool_calls, .. } = event {
                counts.turns += 1;
                counts.tool_calls += tool_calls as u64;
                self.latest_committed_request = Some(counts);
            }
            if let Some(message) = notification(&event)
                && let Err(error) = send(output, message, cancel).await
            {
                break Err(error);
            }
        };
        if transport.is_err() {
            stop.cancel();
        }
        while events.recv().await.is_some() {}
        self.runtime.agent.wait_idle().await;
        transport?;
        if failure {
            return Ok(());
        }

        let usage = self.runtime.tracker.cumulative();
        let mut result = json!({
            "turns": counts.turns,
            "tool_calls": counts.tool_calls,
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "cache_hit_tokens": usage.prompt_cache_hit_tokens,
        });
        if let Some(id) = self.session_id() {
            result["session_id"] = json!(id);
        }
        send(output, response(request.id, Ok(result)), cancel).await
    }
}

async fn read_frame(
    input: &mut (impl AsyncBufRead + Unpin),
    frame: &mut Vec<u8>,
) -> io::Result<bool> {
    frame.clear();
    loop {
        let chunk = input.fill_buf().await?;
        if chunk.is_empty() {
            if frame.is_empty() {
                return Ok(false);
            }
            break;
        }
        let chunk = &chunk[..chunk.len().min(MAX_FRAME - frame.len())];
        if let Some(lf) = chunk.iter().position(|&byte| byte == b'\n') {
            frame.extend_from_slice(&chunk[..lf]);
            input.consume(lf + 1);
            break;
        }
        let len = chunk.len();
        frame.extend_from_slice(chunk);
        input.consume(len);
        if frame.len() == MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "RPC line is too long",
            ));
        }
    }
    if frame.last() == Some(&b'\r') {
        frame.pop();
    }
    Ok(true)
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "RPC connection cancelled")
}

fn response(id: i64, result: Result<Value, RpcError>) -> Value {
    let mut message = match result {
        Ok(result) => json!({"jsonrpc": VERSION, "result": result}),
        Err(error) => json!({"jsonrpc": VERSION, "error": error}),
    };
    if id != 0 {
        message["id"] = json!(id);
    }
    message
}

async fn send(
    output: &mut (impl AsyncWrite + Unpin),
    message: Value,
    cancel: &CancelSignal,
) -> io::Result<()> {
    let mut line = serde_json::to_vec(&message)?;
    line.push(b'\n');
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(cancelled()),
        result = async {
            output.write_all(&line).await?;
            output.flush().await
        } => result,
    }
}

fn notification(event: &Event) -> Option<Value> {
    let mut params = match event {
        Event::TurnStart { index } => json!({"type": "turn_start", "index": index}),
        Event::MessageDelta { delta, reasoning } => json!({
            "type": if *reasoning { "reasoning_delta" } else { "text_delta" },
            "delta": delta,
        }),
        Event::ToolExecStart {
            call_id,
            name,
            args,
        } => {
            json!({"type": "tool_start", "id": call_id, "name": name, "args": args})
        }
        Event::ToolDelta {
            call_id,
            name,
            delta,
            reasoning,
        } => json!({
            "type": "tool_delta", "id": call_id, "name": name, "delta": delta, "reasoning": reasoning,
        }),
        Event::ToolExecEnd {
            call_id,
            name,
            err: Some(err),
            ..
        } => {
            json!({"type": "tool_end", "id": call_id, "name": name, "error": err})
        }
        Event::ToolExecEnd {
            call_id,
            name,
            result,
            ..
        } => json!({
            "type": "tool_end", "id": call_id, "name": name, "result": result, "bytes": result.len(),
        }),
        Event::TurnEnd {
            index,
            tool_calls,
            usage,
        } => json!({
            "type": "turn_end", "index": index, "tool_calls": tool_calls,
            "prompt_tokens": usage.prompt_tokens, "completion_tokens": usage.completion_tokens,
            "cache_hit_tokens": usage.prompt_cache_hit_tokens,
        }),
        _ => return None,
    };
    params
        .as_object_mut()
        .expect("event parameters are an object")
        .retain(|_, value| {
            value.as_str() != Some("")
                && value.as_bool() != Some(false)
                && value.as_i64() != Some(0)
        });
    Some(json!({"jsonrpc": VERSION, "method": "agent/event", "params": params}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_notification_omits_zero_values_and_keeps_utf8_byte_length() {
        let body = |event| notification(&event).unwrap()["params"].clone();
        let end = |err| Event::ToolExecEnd {
            call_id: "call-1".into(),
            name: "read".into(),
            args: "unused".into(),
            result: "中文".into(),
            err,
        };
        assert_eq!(
            body(end(None)),
            json!({"type":"tool_end","id":"call-1","name":"read","result":"中文","bytes":6}),
        );
        assert_eq!(
            body(end(Some("failed".into()))),
            json!({"type":"tool_end","id":"call-1","name":"read","error":"failed"}),
        );
        let delta = |reasoning| Event::ToolDelta {
            call_id: "call-1".into(),
            name: "tool".into(),
            delta: "chunk".into(),
            reasoning,
        };
        assert_eq!(
            body(delta(false)),
            json!({"type":"tool_delta","id":"call-1","name":"tool","delta":"chunk"}),
        );
        assert_eq!(
            body(delta(true)),
            json!({"type":"tool_delta","id":"call-1","name":"tool","delta":"chunk","reasoning":true}),
        );
        assert_eq!(
            body(Event::ToolExecStart {
                call_id: "call-1".into(),
                name: "tool".into(),
                args: "{}".into(),
            }),
            json!({"type":"tool_start","id":"call-1","name":"tool","args":"{}"}),
        );
        assert_eq!(
            body(Event::MessageDelta {
                delta: "thinking".into(),
                reasoning: true,
            }),
            json!({"type":"reasoning_delta","delta":"thinking"}),
        );
    }
}
