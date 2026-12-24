//! Core [`Tool`] trait, controlled [`Registry`] dispatch, strict JSON argument
//! decoding, and UTF-8 safe truncation helpers.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::callbacks::ToolSpec;
use crate::cancel::ExecContext;
use crate::permission::{PermissionError, Workflow};

/// One incremental chunk emitted by a streaming tool during execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamDelta {
    pub delta: String,
    pub reasoning: bool,
}

/// Callback passed to streaming tools to forward live [`StreamDelta`] events.
pub type StreamPush<'a> = &'a mut (dyn FnMut(StreamDelta) -> Result<(), ToolError> + Send);

/// Boxed future returned by [`Tool::execute`] and [`Tool::execute_stream`].
pub type ToolFuture<'a> = Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>>;

/// Read-only metadata view of a registered tool (never exposes executable handles).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolMeta {
    pub name: String,
    pub description: String,
    pub is_read_only: bool,
    pub supports_streaming: bool,
}

/// Outcome of a tool's `Workflow::PlanAnalyze` pre-execution gate on final arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanAnalyzeDecision {
    /// Tool is unconditionally read-only in `PlanAnalyze` (must still avoid disk writes
    /// such as `memory_recall` promotion or `skill` `.stats.jsonl` telemetry appends).
    Allow,
    /// Tool inspects `final_raw_args` and calls `ctx.policy().check(...)` itself.
    DelegateToToolCheck,
    /// Tool is denied immediately by [`Registry`] before `execute` / `execute_stream`.
    Deny {
        reason: String,
        hint: Option<String>,
    },
}

/// Unified tool dispatch and execution error.
#[derive(Debug)]
pub enum ToolError {
    UnknownTool {
        name: String,
        known: Vec<String>,
    },
    PermissionDenied(PermissionError),
    Cancelled(String),
    InvalidArgs(String),
    Execution(String),
    WithNote {
        source: Box<ToolError>,
        note: String,
    },
}

impl ToolError {
    /// Appends a trailing model-visible note (e.g. `[repeat-guard]`) while preserving
    /// the original error prefix, predicates, and `Error::source()` chain.
    pub fn with_note(self, note: impl Into<String>) -> Self {
        Self::WithNote {
            source: Box::new(self),
            note: note.into(),
        }
    }

    /// Reports whether this error (penetrating [`ToolError::WithNote`]) is a permission denial.
    pub fn is_denied(&self) -> bool {
        match self {
            Self::PermissionDenied(err) => err.is_denied(),
            Self::WithNote { source, .. } => source.is_denied(),
            _ => false,
        }
    }

    /// Reports whether this error (penetrating [`ToolError::WithNote`]) is a cancellation.
    pub fn is_cancelled(&self) -> bool {
        match self {
            Self::Cancelled(_) => true,
            Self::WithNote { source, .. } => source.is_cancelled(),
            _ => false,
        }
    }

    /// Reports whether this error (penetrating [`ToolError::WithNote`]) is an unknown tool.
    pub fn is_unknown_tool(&self) -> bool {
        match self {
            Self::UnknownTool { .. } => true,
            Self::WithNote { source, .. } => source.is_unknown_tool(),
            _ => false,
        }
    }
}

impl From<PermissionError> for ToolError {
    fn from(err: PermissionError) -> Self {
        Self::PermissionDenied(err)
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTool { name, known } => {
                write!(f, "unknown tool: {name} (known: {known:?})")
            }
            Self::PermissionDenied(err) => fmt::Display::fmt(err, f),
            Self::Cancelled(msg) => write!(f, "cancelled: {msg}"),
            Self::InvalidArgs(msg) => f.write_str(msg),
            Self::Execution(msg) => f.write_str(msg),
            Self::WithNote { source, note } => write!(f, "{source}\n\n{note}"),
        }
    }
}

impl std::error::Error for ToolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::PermissionDenied(err) => Some(err),
            Self::WithNote { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

/// Errors produced when building or mutating a [`Registry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    DuplicateTool(String),
    InvalidSchema { name: String, detail: String },
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateTool(name) => write!(f, "tools: duplicate tool name {name}"),
            Self::InvalidSchema { name, detail } => {
                write!(f, "tools: invalid JSON object schema for {name}: {detail}")
            }
        }
    }
}

impl std::error::Error for RegistryError {}

/// Contract implemented by every in-process tool registered in [`Registry`].
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn schema_json(&self) -> &str;

    fn is_read_only(&self) -> bool {
        false
    }

    fn supports_streaming(&self) -> bool {
        false
    }

    /// Evaluates whether this tool may proceed under [`Workflow::PlanAnalyze`] on
    /// post-hook `final_raw_args`. Defaults to fail-closed [`PlanAnalyzeDecision::Deny`].
    fn plan_analyze_check(&self, _final_raw_args: &str) -> PlanAnalyzeDecision {
        PlanAnalyzeDecision::Deny {
            reason: format!("plan mode: {} is not allowed", self.name()),
            hint: Some("produce a plan in your response instead".into()),
        }
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw_args: &'a str) -> ToolFuture<'a>;

    fn execute_stream<'a>(
        &'a self,
        ctx: &'a ExecContext,
        raw_args: &'a str,
        _push: StreamPush<'a>,
    ) -> ToolFuture<'a> {
        self.execute(ctx, raw_args)
    }
}

struct RegisteredTool {
    tool: Arc<dyn Tool>,
    schema: Value,
    source: ToolSource,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolSource {
    External,
    Builtin,
    Mcp,
}

/// Controlled tool registry owning registered tools and freezing sorted wire specs.
///
/// Intentionally does NOT expose raw `Arc<dyn Tool>` handles; callers must inspect
/// tools via [`Registry::meta`] and execute exclusively through [`Registry::dispatch`]
/// or [`Registry::dispatch_stream`].
pub struct Registry {
    entries: Vec<RegisteredTool>,
    by_name: HashMap<String, usize>,
    frozen_wire: OnceLock<Vec<ToolSpec>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry")
            .field("names", &self.names())
            .field("frozen", &self.frozen_wire.get().is_some())
            .finish()
    }
}

impl Registry {
    /// Creates an empty [`Registry`].
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            by_name: HashMap::new(),
            frozen_wire: OnceLock::new(),
        }
    }

    /// Registers a tool after verifying name uniqueness and parsing its JSON object schema once.
    pub fn register(&mut self, tool: Arc<dyn Tool>) -> Result<&mut Self, RegistryError> {
        self.register_from(tool, ToolSource::External)
    }

    pub(crate) fn register_builtin(
        &mut self,
        tool: Arc<dyn Tool>,
    ) -> Result<&mut Self, RegistryError> {
        self.register_from(tool, ToolSource::Builtin)
    }

    pub(crate) fn register_mcp(
        &mut self,
        tool: Arc<crate::mcptool::Bridge>,
    ) -> Result<&mut Self, RegistryError> {
        self.register_from(tool, ToolSource::Mcp)
    }

    pub(crate) fn contains_builtin(&self, name: &str) -> bool {
        self.by_name
            .get(name)
            .is_some_and(|&index| self.entries[index].source == ToolSource::Builtin)
    }

    pub(crate) fn inherit_mcp(
        &mut self,
        parent: &Registry,
        allowed: &std::collections::BTreeSet<&str>,
    ) -> Result<(), RegistryError> {
        for name in allowed {
            if let Some(&index) = parent.by_name.get(*name) {
                let entry = &parent.entries[index];
                if entry.source == ToolSource::Mcp {
                    self.register_from(entry.tool.clone(), ToolSource::Mcp)?;
                }
            }
        }
        Ok(())
    }

    fn register_from(
        &mut self,
        tool: Arc<dyn Tool>,
        source: ToolSource,
    ) -> Result<&mut Self, RegistryError> {
        let name = tool.name().to_string();
        if self.by_name.contains_key(&name) {
            return Err(RegistryError::DuplicateTool(name));
        }
        let schema: Value =
            serde_json::from_str(tool.schema_json()).map_err(|e| RegistryError::InvalidSchema {
                name: name.clone(),
                detail: e.to_string(),
            })?;
        if !schema.is_object() {
            return Err(RegistryError::InvalidSchema {
                name,
                detail: "schema root must be a JSON object".into(),
            });
        }
        let idx = self.entries.len();
        self.entries.push(RegisteredTool {
            tool,
            schema,
            source,
        });
        self.by_name.insert(name, idx);
        Ok(self)
    }

    /// Returns read-only metadata for `name`, or `None` if unregistered.
    pub fn meta(&self, name: &str) -> Option<ToolMeta> {
        let idx = *self.by_name.get(name)?;
        let t = &self.entries[idx].tool;
        Some(ToolMeta {
            name: t.name().to_string(),
            description: t.description().to_string(),
            is_read_only: t.is_read_only(),
            supports_streaming: t.supports_streaming(),
        })
    }

    pub fn contains(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Reports whether the wire schema has been frozen by a call to [`Self::wire`].
    pub fn is_frozen(&self) -> bool {
        self.frozen_wire.get().is_some()
    }

    /// Returns registered tool names in lexicographically sorted order.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.by_name.keys().cloned().collect();
        names.sort();
        names
    }

    /// Returns the deterministically sorted wire [`ToolSpec`] slice, frozen on first call.
    pub fn wire(&self) -> &[ToolSpec] {
        self.frozen_wire.get_or_init(|| {
            let mut indices: Vec<usize> = (0..self.entries.len()).collect();
            indices.sort_by(|&a, &b| self.entries[a].tool.name().cmp(self.entries[b].tool.name()));
            indices
                .into_iter()
                .map(|idx| {
                    let entry = &self.entries[idx];
                    ToolSpec {
                        name: entry.tool.name().to_string(),
                        description: entry.tool.description().to_string(),
                        schema: entry.schema.clone(),
                    }
                })
                .collect()
        })
    }

    /// Filters the registry to retain only tools named in `keep`.
    ///
    /// An empty `keep` slice is a no-op; unknown names are ignored; duplicates are deduplicated.
    pub fn whitelist<S: AsRef<str>>(&mut self, keep: &[S]) -> &mut Self {
        if keep.is_empty() {
            return self;
        }
        let keep_set: HashSet<&str> = keep.iter().map(AsRef::as_ref).collect();
        let old = std::mem::take(&mut self.entries);
        self.by_name.clear();
        for entry in old {
            if keep_set.contains(entry.tool.name()) {
                let idx = self.entries.len();
                let name = entry.tool.name().to_string();
                self.entries.push(entry);
                self.by_name.insert(name, idx);
            }
        }
        self
    }

    /// Controlled single-call dispatch enforcing [`Workflow::PlanAnalyze`] before execution.
    pub async fn dispatch(
        &self,
        ctx: &ExecContext,
        name: &str,
        final_raw_args: &str,
    ) -> Result<String, ToolError> {
        let tool = self.get_checked(ctx, name, final_raw_args)?;
        tool.execute(ctx, final_raw_args).await
    }

    /// Controlled streaming dispatch enforcing [`Workflow::PlanAnalyze`] before any delta
    /// or execution can occur.
    pub async fn dispatch_stream(
        &self,
        ctx: &ExecContext,
        name: &str,
        final_raw_args: &str,
        push: StreamPush<'_>,
    ) -> Result<String, ToolError> {
        let tool = self.get_checked(ctx, name, final_raw_args)?;
        if tool.supports_streaming() {
            tool.execute_stream(ctx, final_raw_args, push).await
        } else {
            tool.execute(ctx, final_raw_args).await
        }
    }

    fn get_checked(
        &self,
        ctx: &ExecContext,
        name: &str,
        final_raw_args: &str,
    ) -> Result<Arc<dyn Tool>, ToolError> {
        let Some(&idx) = self.by_name.get(name) else {
            return Err(ToolError::UnknownTool {
                name: name.to_string(),
                known: self.names(),
            });
        };
        let tool = Arc::clone(&self.entries[idx].tool);
        if ctx.workflow() == Workflow::PlanAnalyze {
            match tool.plan_analyze_check(final_raw_args) {
                PlanAnalyzeDecision::Allow | PlanAnalyzeDecision::DelegateToToolCheck => {}
                PlanAnalyzeDecision::Deny { reason, hint } => {
                    let detail = match hint {
                        Some(h) if !h.is_empty() => format!("{reason} — {h}"),
                        _ => reason,
                    };
                    return Err(ToolError::PermissionDenied(PermissionError::denied(detail)));
                }
            }
        }
        Ok(tool)
    }
}

/// Verifies the cross-tool invariant that no tool simultaneously declares both
/// `supports_streaming()` and `is_read_only()` (prevents interleaved TUI deltas).
pub fn assert_no_tool_streams_and_is_read_only(reg: &Registry) -> Result<(), String> {
    for name in reg.names() {
        if let Some(meta) = reg.meta(&name)
            && meta.supports_streaming
            && meta.is_read_only
        {
            return Err(format!(
                "{}: implements both supports_streaming and is_read_only — concurrent read-only dispatch would interleave live deltas",
                meta.name
            ));
        }
    }
    Ok(())
}

/// Decodes a JSON object argument string strictly (rejecting non-object inputs upfront
/// and wrapping parse / unknown-field errors with truncated raw input + valid field names).
pub fn unmarshal_strict<T: DeserializeOwned>(
    tool_name: &str,
    raw: &str,
    valid_fields: &[&str],
) -> Result<T, ToolError> {
    let trimmed = raw.trim_start();
    if !trimmed.starts_with('{') {
        return Err(ToolError::InvalidArgs(format!(
            "{tool_name}: bad arguments: expected JSON object. Got: {}. Valid fields: {}",
            truncate_args(raw, 200),
            valid_fields.join(", ")
        )));
    }
    serde_json::from_str(raw).map_err(|err| {
        ToolError::InvalidArgs(format!(
            "{tool_name}: bad arguments: {err}. Got: {}. Valid fields: {}",
            truncate_args(raw, 200),
            valid_fields.join(", ")
        ))
    })
}

/// Constructs a standardized missing-required-field [`ToolError::InvalidArgs`].
pub fn missing_field(tool_name: &str, field: &str, raw: &str, valid_fields: &[&str]) -> ToolError {
    ToolError::InvalidArgs(format!(
        "{tool_name}: {field} is required. Got: {}. Valid fields: {}",
        truncate_args(raw, 200),
        valid_fields.join(", ")
    ))
}

/// UTF-8 character-boundary safe byte truncation (compatible with Rust 1.90.0).
pub fn truncate_args(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let cut = floor_char_boundary(s, max_bytes);
    format!("{}…", &s[..cut])
}

pub(crate) fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut i = max_bytes;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}
