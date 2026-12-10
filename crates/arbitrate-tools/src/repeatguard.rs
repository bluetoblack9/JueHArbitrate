//! Session-scoped repeated tool call detector (`[3, 5, 8]` escalating nudges).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::cancel::ExecContext;
use crate::registry::{
    PlanAnalyzeDecision, StreamPush, Tool, ToolError, ToolFuture, floor_char_boundary,
};

const REPEAT_THRESHOLDS: [usize; 3] = [3, 5, 8];
const MAX_ARG_PREVIEW_BYTES: usize = 500;

/// Normalizes a JSON argument string into a deterministic key-sorted compact representation.
///
/// Falls back to the raw string when input is empty or malformed JSON.
pub fn canonical_args(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return raw.to_string();
    };
    serde_json::to_string(&val).unwrap_or_else(|_| raw.to_string())
}

/// Thread-safe counter tracking identical `(tool_name, canonical_args)` calls per session.
#[derive(Debug, Default)]
pub struct RepeatGuard {
    counts: Mutex<HashMap<String, usize>>,
}

impl RepeatGuard {
    /// Creates an empty [`RepeatGuard`] for a single session.
    pub fn new() -> Self {
        Self {
            counts: Mutex::new(HashMap::new()),
        }
    }

    /// Increments and returns the call count for `(name, raw_args)`.
    pub fn record(&self, name: &str, raw_args: &str) -> usize {
        let key = format!("{name}\0{}", canonical_args(raw_args));
        let mut map = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(key).or_insert(0);
        *entry += 1;
        *entry
    }

    /// Returns the escalating model-visible reminder at thresholds `[3, 5, 8]`, or `None`.
    pub fn reminder_for(name: &str, raw_args: &str, count: usize) -> Option<String> {
        if !REPEAT_THRESHOLDS.contains(&count) {
            return None;
        }
        let mut preview = canonical_args(raw_args);
        if preview.len() > MAX_ARG_PREVIEW_BYTES {
            let cut = floor_char_boundary(&preview, MAX_ARG_PREVIEW_BYTES);
            preview.truncate(cut);
            preview.push_str("…(truncated)");
        }
        let advice = if count >= 8 {
            "You are almost certainly stuck in a loop. Stop repeating this call. \
             State plainly what you have tried and what is blocking you, or ask the user \
             with ask_user — another identical call will not produce a different result."
        } else if count >= 5 {
            "Repeating an identical call rarely produces a different result. \
             Change the arguments, try a different tool, or explain what you are stuck on."
        } else {
            "If the previous results were not what you needed, change the arguments \
             or approach rather than re-running the same call."
        };
        Some(format!(
            "[repeat-guard] This is call #{count} to `{name}` with identical arguments: {preview}\n{advice}"
        ))
    }
}

/// Wraps `tool` with a single [`RepeatGuard`] decorator preserving all tool traits
/// (`is_read_only`, `supports_streaming`, `plan_analyze_check`).
///
/// When `guard` is `None`, returns `tool` unchanged.
pub fn with_repeat_guard(tool: Arc<dyn Tool>, guard: Option<Arc<RepeatGuard>>) -> Arc<dyn Tool> {
    match guard {
        None => tool,
        Some(guard) => Arc::new(GuardedTool { inner: tool, guard }),
    }
}

struct GuardedTool {
    inner: Arc<dyn Tool>,
    guard: Arc<RepeatGuard>,
}

impl Tool for GuardedTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn schema_json(&self) -> &str {
        self.inner.schema_json()
    }

    fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }

    fn supports_streaming(&self) -> bool {
        self.inner.supports_streaming()
    }

    fn plan_analyze_check(&self, final_raw_args: &str) -> PlanAnalyzeDecision {
        self.inner.plan_analyze_check(final_raw_args)
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw_args: &'a str) -> ToolFuture<'a> {
        let count = self.guard.record(self.inner.name(), raw_args);
        Box::pin(async move {
            let outcome = self.inner.execute(ctx, raw_args).await;
            attach_reminder(self.inner.name(), raw_args, count, outcome)
        })
    }

    fn execute_stream<'a>(
        &'a self,
        ctx: &'a ExecContext,
        raw_args: &'a str,
        push: StreamPush<'a>,
    ) -> ToolFuture<'a> {
        // Delegate directly to inner.execute_stream (never loops back into Self::execute)
        // and never pushes the reminder as a live StreamDelta.
        let count = self.guard.record(self.inner.name(), raw_args);
        Box::pin(async move {
            let outcome = self.inner.execute_stream(ctx, raw_args, push).await;
            attach_reminder(self.inner.name(), raw_args, count, outcome)
        })
    }
}

fn attach_reminder(
    name: &str,
    raw_args: &str,
    count: usize,
    outcome: Result<String, ToolError>,
) -> Result<String, ToolError> {
    let Some(note) = RepeatGuard::reminder_for(name, raw_args, count) else {
        return outcome;
    };
    match outcome {
        Ok(res) => {
            if res.trim().is_empty() {
                Ok(note)
            } else {
                Ok(format!("{res}\n\n{note}"))
            }
        }
        Err(err) => Err(err.with_note(note)),
    }
}
