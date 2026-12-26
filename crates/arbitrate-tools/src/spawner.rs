//! Interfaces and validation for foreground, background, and continued child agents.

use std::{collections::BTreeSet, future::Future, pin::Pin, sync::Arc};

use arbitrate_core::{
    agenttypes::{Definition, Origin, Set, valid_name},
    pricing::{MODEL_GLM_53, MODEL_OPENCODE_V41_FLASH, MODEL_V41_FLASH},
};

use crate::{
    cancel::ExecContext,
    permission::{PermissionError, Restriction, Workflow},
    registry::{ToolError, floor_char_boundary, missing_field},
};

pub(crate) const NAME: &str = "agent";
pub(crate) const FIELDS: &[&str] = &[
    "description",
    "prompt",
    "subagent_type",
    "isolation",
    "run_in_background",
    "session_id",
    "provider",
    "model",
];
pub(crate) const GENERAL_PURPOSE: &str = "general-purpose";
pub(crate) const DESCRIPTION_BYTES: usize = 120;
pub(crate) const MAX_PROMPT_BYTES: usize = 32 * 1024;
const MAX_SUMMARY_BYTES: usize = 4096;
const EXCLUDED_TOOLS: &[&str] = &["agent", "ask_user"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Isolation {
    #[default]
    None,
    Worktree,
}

/// Request passed across the tools-to-agent boundary without referencing agent types.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpawnRequest {
    pub description: String,
    pub prompt: String,
    pub agent_type: String,
    pub provider: String,
    pub model: String,
    pub isolation: Isolation,
    pub parent_turn: usize,
    pub background: bool,
    pub session_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnStatus {
    Completed,
    BackgroundStarted,
    Failed,
    Killed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnResult {
    pub subagent_id: String,
    pub status: SpawnStatus,
    pub output: String,
    pub diagnostics: Vec<String>,
}

pub type SpawnFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SpawnResult, ToolError>> + Send + 'a>>;

/// Trusted host implementation of the foreground, background, and continuation execution boundary.
pub trait AgentSpawner: Send + Sync {
    fn spawn(&self, ctx: ExecContext, request: SpawnRequest) -> SpawnFuture<'_>;
}

#[derive(Debug)]
pub enum ResolveError {
    Tool(ToolError),
    Failure { reason: &'static str, hint: String },
}

impl ResolveError {
    fn spawn_error(hint: impl Into<String>) -> Self {
        Self::Failure {
            reason: "spawn_error",
            hint: hint.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteProvider {
    DeepSeek,
    Glm,
    OpenCode,
}

impl RouteProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeepSeek => "deepseek",
            Self::Glm => "glm",
            Self::OpenCode => "opencode",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub provider: RouteProvider,
    pub model: &'static str,
}

const ROUTES: [Route; 3] = [
    Route {
        provider: RouteProvider::DeepSeek,
        model: MODEL_V41_FLASH,
    },
    Route {
        provider: RouteProvider::Glm,
        model: MODEL_GLM_53,
    },
    Route {
        provider: RouteProvider::OpenCode,
        model: MODEL_OPENCODE_V41_FLASH,
    },
];

fn route(provider: &str, model: &str) -> Result<Option<Route>, String> {
    if provider.is_empty() {
        return if model.is_empty() {
            Ok(None)
        } else {
            ROUTES
                .iter()
                .copied()
                .find(|route| route.model == model)
                .map(Some)
                .ok_or_else(|| {
                    format!("unknown model {model:?} — known: {MODEL_V41_FLASH}, {MODEL_GLM_53}, {MODEL_OPENCODE_V41_FLASH}")
                })
        };
    }
    let route = ROUTES
        .iter()
        .copied()
        .find(|route| route.provider.as_str() == provider)
        .ok_or_else(|| format!("unknown provider {provider:?} — valid: deepseek, glm, opencode"))?;
    if !model.is_empty() && model != route.model {
        return Err(format!(
            "model {model:?} does not belong to provider {provider:?} — known: {}",
            route.model
        ));
    }
    Ok(Some(route))
}

#[derive(Debug)]
pub struct ResolvedTemplate {
    pub name: String,
    pub body: String,
    pub restriction: Restriction,
    pub tool_names: Vec<String>,
    pub route: Option<Route>,
}

#[derive(Clone)]
pub struct Templates(Arc<Set>);

impl Templates {
    pub fn new(definitions: Arc<Set>) -> Self {
        Self(definitions)
    }

    pub fn definitions(&self) -> &Set {
        &self.0
    }

    pub fn warnings(&self, parent_tool_names: &[String]) -> Vec<String> {
        let parent: BTreeSet<_> = parent_tool_names.iter().map(String::as_str).collect();
        self.0
            .list()
            .into_iter()
            .filter(|def| def.origin != Origin::Builtin)
            .flat_map(|def| {
                let source = if def.source.is_empty() {
                    &def.name
                } else {
                    &def.source
                };
                let mut warnings = Vec::new();
                if let Err(error) = validate_definition(def) {
                    warnings.push(format!("{source}: {error}"));
                }
                let unknown = unknown_file_tools(def, &parent);
                if !unknown.is_empty() {
                    let unknown = unknown.into_iter().collect::<Vec<_>>().join(", ");
                    warnings.push(format!(
                        "{source}: tools: unknown to the parent registry: {unknown} — spawns of this type use the general-purpose tool set"
                    ));
                }
                warnings
            })
            .collect()
    }

    pub fn resolve(
        &self,
        ctx: &ExecContext,
        request: &SpawnRequest,
        parent_tool_names: &[String],
    ) -> Result<ResolvedTemplate, ResolveError> {
        let (def, route) = self.validated(ctx.workflow(), request)?;
        let parent: BTreeSet<_> = parent_tool_names.iter().map(String::as_str).collect();
        let inherit = def.tools.is_empty() || !unknown_file_tools(def, &parent).is_empty();
        let tool_names = parent
            .into_iter()
            .filter(|name| {
                !EXCLUDED_TOOLS.contains(name)
                    && (inherit || def.tools.iter().any(|allowed| allowed == name))
            })
            .map(str::to_owned)
            .collect();
        Ok(ResolvedTemplate {
            name: def.name.clone(),
            body: def.body.clone(),
            restriction: Restriction {
                workflow: (def.workflow == "plan-analyze").then_some(Workflow::PlanAnalyze),
                ..Default::default()
            },
            tool_names,
            route,
        })
    }

    pub(crate) fn validate(
        &self,
        workflow: Workflow,
        request: &SpawnRequest,
    ) -> Result<(), ResolveError> {
        self.validated(workflow, request).map(|_| ())
    }

    fn validated(
        &self,
        workflow: Workflow,
        request: &SpawnRequest,
    ) -> Result<(&Definition, Option<Route>), ResolveError> {
        validate_input(&request.description, &request.prompt, "{}")?;
        let name = if request.agent_type.is_empty() {
            GENERAL_PURPOSE
        } else {
            &request.agent_type
        };
        let def = self
            .0
            .get(name)
            .ok_or_else(|| ResolveError::spawn_error(format!("unknown subagent type {name:?}")))?;
        if workflow == Workflow::PlanAnalyze
            && (def.workflow != "plan-analyze" || request.isolation == Isolation::Worktree)
        {
            return Err(ResolveError::Tool(
                PermissionError::denied(
                    "plan analysis only permits analysis agents without worktree isolation",
                )
                .into(),
            ));
        }
        validate_definition(def).map_err(ResolveError::spawn_error)?;
        let provider = field_override(&request.provider, &def.provider);
        let model = field_override(&request.model, &def.model);
        let route = route(provider, model).map_err(ResolveError::spawn_error)?;
        Ok((def, route))
    }
}

pub(crate) fn validate_input(
    description: &str,
    prompt: &str,
    raw: &str,
) -> Result<(), ResolveError> {
    for (field, value) in [("description", description), ("prompt", prompt)] {
        if value.is_empty() {
            return Err(ResolveError::Tool(missing_field(NAME, field, raw, FIELDS)));
        }
    }
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(ResolveError::Failure {
            reason: "prompt_too_long",
            hint: "prompt exceeds 32 KB; split the task into smaller subagent calls".into(),
        });
    }
    Ok(())
}

fn field_override<'a>(given: &'a str, default: &'a str) -> &'a str {
    if given.is_empty() { default } else { given }
}

fn validate_definition(def: &Definition) -> Result<(), String> {
    if !valid_name(&def.name) || def.description.is_empty() {
        return Err("invalid agent definition name or missing description".into());
    }
    let empty_role_allowed =
        def.name == GENERAL_PURPOSE && matches!(def.origin, Origin::Builtin | Origin::Config);
    if def.body.trim().is_empty() && !empty_role_allowed {
        return Err("empty body — the role prompt is a required field".into());
    }
    if !def.workflow.is_empty() && def.workflow != "plan-analyze" {
        return Err(format!(
            "workflow: {:?} — only \"plan-analyze\" is allowed",
            def.workflow
        ));
    }
    for tool in &def.tools {
        if EXCLUDED_TOOLS.contains(&tool.as_str()) {
            return Err(format!("tools: {tool:?} is never allowed in an agent type"));
        }
    }
    route(&def.provider, &def.model).map(|_| ())
}

fn unknown_file_tools<'a>(def: &'a Definition, parent: &BTreeSet<&str>) -> BTreeSet<&'a str> {
    if !matches!(def.origin, Origin::Project | Origin::User) {
        return BTreeSet::new();
    }
    def.tools
        .iter()
        .map(String::as_str)
        .filter(|name| !parent.contains(name))
        .collect()
}

pub fn short_sid(sub_id: &str) -> &str {
    match sub_id.rsplit_once('-') {
        Some((_, last)) if !last.is_empty() => last,
        _ => sub_id,
    }
}

fn format_headline_and_body(summary: &str) -> (&str, &str, &'static str) {
    let headline = summary
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let headline = &headline[..floor_char_boundary(headline, DESCRIPTION_BYTES)];
    let (body, suffix) = if summary.len() > MAX_SUMMARY_BYTES {
        (
            &summary[..floor_char_boundary(summary, MAX_SUMMARY_BYTES)],
            "\n…(truncated)",
        )
    } else {
        (summary, "")
    };
    (headline, body, suffix)
}

pub fn format_completed(sub_id: &str, summary: &str, turns: usize, total_tokens: i64) -> String {
    let (headline, body, suffix) = format_headline_and_body(summary);
    let id = short_sid(sub_id);
    format!(
        "[agent: completed] {headline}\n\n{body}{suffix}\n\n— sub-sid: {id} · turns: {turns} · tokens: {total_tokens}"
    )
}

pub fn format_continued(
    sub_id: &str,
    resumed_from: &str,
    summary: &str,
    turns: usize,
    total_tokens: i64,
) -> String {
    let (headline, body, suffix) = format_headline_and_body(summary);
    let id = short_sid(sub_id);
    let old = short_sid(resumed_from);
    format!(
        "[agent: completed] {headline}\n\n{body}{suffix}\n\n— sub-sid: {id} · resumed-from: {old} · turns: {turns} · tokens: {total_tokens}"
    )
}

pub fn format_failed(sub_id: &str, reason: &str, hint: &str) -> String {
    let gap = if hint.is_empty() { "" } else { " " };
    let id = short_sid(sub_id);
    format!("[agent: failed reason={reason}]{gap}{hint}\n\n— sub-sid: {id}")
}

pub fn format_background_started(full_sub_id: &str, description: &str) -> String {
    format!(
        "[agent: background started sub-sid={full_sub_id}] {description}\n\n— runner active; final summary will arrive as a <context> note on a later turn (or on resume). Track via /agents."
    )
}

pub fn format_background_done(
    full_sub_id: &str,
    resumed_from: Option<&str>,
    summary: &str,
    turns: usize,
    total_tokens: i64,
) -> String {
    let (headline, body, suffix) = format_headline_and_body(summary);
    let id = short_sid(full_sub_id);
    let lineage = match resumed_from.filter(|s| !s.is_empty()) {
        Some(old) => format!(" · resumed-from: {}", short_sid(old)),
        None => String::new(),
    };
    format!(
        "[agent: background done sub-sid={full_sub_id}] {headline}\n\n{body}{suffix}\n\n— sub-sid: {id}{lineage} · turns: {turns} · tokens: {total_tokens}"
    )
}

pub fn format_background_failed(sub_id: &str, reason: &str, hint: &str) -> String {
    let gap = if hint.is_empty() { "" } else { " " };
    let id = short_sid(sub_id);
    format!("[agent: background failed reason={reason}]{gap}{hint}\n\n— sub-sid: {id}")
}

pub fn format_background_resumed(
    full_sub_id: &str,
    resumed_from: Option<&str>,
    summary: &str,
    total_tokens: u64,
) -> String {
    let (headline, body, suffix) = format_headline_and_body(summary);
    let id = short_sid(full_sub_id);
    let lineage = match resumed_from.filter(|s| !s.is_empty()) {
        Some(old) => format!(" · resumed-from: {}", short_sid(old)),
        None => String::new(),
    };
    format!(
        "[agent: background done sub-sid={full_sub_id}] {headline}\n\n{body}{suffix}\n\n— sub-sid: {id}{lineage} · tokens: {total_tokens} — delivered on session resume"
    )
}

pub fn format_background_lost(full_sub_id: &str, status: &str, description: &str) -> String {
    let desc_part = if description.is_empty() {
        String::new()
    } else {
        format!(" — {description}")
    };
    let why = if status == "orphaned" {
        "owning process died before this run finished"
    } else {
        "transcript missing"
    };
    format!(
        "[agent: background lost sub-sid={full_sub_id}] status={status}{desc_part}\n\n— no summary available ({why}); check /agents or re-spawn the task if still needed."
    )
}
