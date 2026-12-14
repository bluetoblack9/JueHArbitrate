//! Project-memory tools sharing one loaded session project.

use std::fmt::Write;
use std::sync::Arc;

use arbitrate_state::memory::{Entry, MemoryError, ObservationWrite, ProjectMemory};
use serde::{Deserialize, Deserializer};

use crate::cancel::{CancelSignal, ExecContext};
use crate::permission::{Action, Display, Kind, Workflow};
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, missing_field, truncate_args,
    unmarshal_strict,
};

const RECALL: &str = r#"{"type":"object","properties":{"name":{"type":"string"},"query":{"type":"string","description":"Case-insensitive substring of active entry taglines or tags."}},"oneOf":[{"required":["name"]},{"required":["query"]}],"additionalProperties":false}"#;
const CANDIDATE: &str = r#"{"type":"object","properties":{"name":{"type":"string","description":"Unique kebab-case entry name."},"tagline":{"type":"string","description":"One-line lesson or decision."},"content":{"type":"string","description":"Full rationale, up to 500 words."},"tags":{"type":"array","items":{"type":"string"},"description":"Optional categories, most representative first."}},"required":["name","tagline","content"],"additionalProperties":false}"#;
const AMEND: &str = r#"{"type":"object","properties":{"name":{"type":"string"},"append_content":{"type":"string","description":"New rationale to append under a timestamp."}},"required":["name","append_content"],"additionalProperties":false}"#;
const ARCHIVE: &str = r#"{"type":"object","properties":{"name":{"type":"string"},"reason":{"type":"string","description":"Reason for archiving the entry."}},"required":["name","reason"],"additionalProperties":false}"#;
const UNAVAILABLE: &str = "memory is not available in this session (no project memory loaded)";
const SUMMARY_BYTES: usize = 16 * 1024;
const ERROR_BYTES: usize = 512;

pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;
/// A nonblocking session queue that accepts a validated observation candidate.
pub type EnqueueFn = Arc<dyn Fn(&ExecContext, Entry) + Send + Sync>;

/// Commits an accepted observation under the execution context's automatic-effects gate.
pub fn commit_observation(
    project: &ProjectMemory,
    ctx: &ExecContext,
    session: &CancelSignal,
    entry: Entry,
    now: i64,
) -> Result<ObservationWrite, MemoryError> {
    let can_commit = || !ctx.is_cancelled() && !session.is_cancelled();
    if !can_commit() {
        return Ok(ObservationWrite::Skipped);
    }
    ctx.policy()
        .allow_automatic_effect(|| project.add_observation(entry, now, can_commit))
        .unwrap_or(Ok(ObservationWrite::Skipped))
}

pub struct MemoryTools {
    project: Option<Arc<ProjectMemory>>,
    clock: ClockFn,
    save: bool,
    enqueue: Option<EnqueueFn>,
}

impl MemoryTools {
    pub fn new(
        project: Option<Arc<ProjectMemory>>,
        clock: ClockFn,
        save: bool,
        enqueue: Option<EnqueueFn>,
    ) -> Self {
        Self {
            project,
            clock,
            save,
            enqueue,
        }
    }

    /// A no-save session exposes no memory tools. A saved session with an
    /// unavailable project still exposes the four explicit entry points.
    pub fn into_tools(self) -> Vec<Arc<dyn Tool>> {
        if !self.save {
            return Vec::new();
        }
        let observe = self.project.is_some() && self.enqueue.is_some();
        let shared = Arc::new(self);
        let mut kinds = vec![
            Operation::Recall,
            Operation::Remember,
            Operation::Amend,
            Operation::Archive,
        ];
        if observe {
            kinds.push(Operation::Observe);
        }
        kinds
            .into_iter()
            .map(|operation| {
                Arc::new(MemoryTool {
                    shared: Arc::clone(&shared),
                    operation,
                }) as Arc<dyn Tool>
            })
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Recall,
    Remember,
    Amend,
    Archive,
    Observe,
}

struct MemoryTool {
    shared: Arc<MemoryTools>,
    operation: Operation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecallArgs {
    #[serde(default, deserialize_with = "present_string")]
    name: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    query: Option<String>,
}

fn present_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidateArgs {
    #[serde(default)]
    name: String,
    #[serde(default)]
    tagline: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AmendArgs {
    #[serde(default)]
    name: String,
    #[serde(default)]
    append_content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveArgs {
    #[serde(default)]
    name: String,
    #[serde(default)]
    reason: String,
}

impl Tool for MemoryTool {
    fn name(&self) -> &str {
        match self.operation {
            Operation::Recall => "memory_recall",
            Operation::Remember => "memory_remember",
            Operation::Amend => "memory_amend",
            Operation::Archive => "memory_archive",
            Operation::Observe => "memory_observe",
        }
    }

    fn description(&self) -> &str {
        match self.operation {
            Operation::Recall => {
                "Fetch a full project-memory entry by exact name or search active entries by tagline or tag. Only named recalls update recall metadata."
            }
            Operation::Remember => {
                "Save a durable project lesson or decision to project memory. Reusing the same name replaces its rationale."
            }
            Operation::Amend => {
                "Append timestamped information to a project-memory entry while preserving its existing rationale."
            }
            Operation::Archive => {
                "Move an outdated project-memory entry out of the active index and preserve its full rationale in the archive."
            }
            Operation::Observe => {
                "Submit a candidate project lesson for asynchronous filtering without blocking the conversation."
            }
        }
    }

    fn schema_json(&self) -> &str {
        match self.operation {
            Operation::Recall => RECALL,
            Operation::Remember | Operation::Observe => CANDIDATE,
            Operation::Amend => AMEND,
            Operation::Archive => ARCHIVE,
        }
    }

    fn plan_analyze_check(&self, _: &str) -> PlanAnalyzeDecision {
        match self.operation {
            Operation::Recall => PlanAnalyzeDecision::Allow,
            _ => PlanAnalyzeDecision::Deny {
                reason: format!("plan mode: {} is not allowed", self.name()),
                hint: Some("produce a plan in your response instead".into()),
            },
        }
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            let tool = self.name();
            match self.operation {
                Operation::Recall => self.recall(ctx, raw),
                Operation::Remember | Operation::Observe => {
                    const FIELDS: &[&str] = &["name", "tagline", "content", "tags"];
                    let args: CandidateArgs = unmarshal_strict(tool, raw, FIELDS)?;
                    for (field, value) in [
                        ("name", &args.name),
                        ("tagline", &args.tagline),
                        ("content", &args.content),
                    ] {
                        require_field(tool, field, value, raw, FIELDS)?;
                    }
                    let mut entry = Entry::new(args.name, args.tagline, args.content);
                    entry.tags = args.tags;
                    let project = self.require_project()?;
                    if self.operation == Operation::Observe {
                        ensure_active(ctx, tool)?;
                        // The queue can inspect the context. Its eventual write has its own gate.
                        if ctx.workflow() == Workflow::PlanAnalyze {
                            return Err(crate::permission::PermissionError::denied(format!(
                                "plan mode: {tool} is not allowed"
                            ))
                            .into());
                        }
                        (self
                            .shared
                            .enqueue
                            .as_ref()
                            .expect("registered observation queue"))(
                            ctx, entry
                        );
                        return Ok(String::new());
                    }
                    let now = self
                        .authorize_write(ctx, &entry.name, Some(&entry.tagline))
                        .await?;
                    let entry = project
                        .add(entry, now)
                        .map_err(|err| self.state_error(err))?;
                    Ok(format!(
                        "remembered {:?} in project memory",
                        truncate_args(&entry.name, ERROR_BYTES)
                    ))
                }
                Operation::Amend => {
                    const FIELDS: &[&str] = &["name", "append_content"];
                    let args: AmendArgs = unmarshal_strict(tool, raw, FIELDS)?;
                    require_field(tool, "name", &args.name, raw, FIELDS)?;
                    require_field(tool, "append_content", &args.append_content, raw, FIELDS)?;
                    let project = self.require_project()?;
                    let now = self.authorize_write(ctx, &args.name, None).await?;
                    self.write_result(
                        project.amend(&args.name, args.append_content.trim(), now),
                        |name| format!("appended to {name:?}"),
                    )
                }
                Operation::Archive => {
                    const FIELDS: &[&str] = &["name", "reason"];
                    let args: ArchiveArgs = unmarshal_strict(tool, raw, FIELDS)?;
                    require_field(tool, "name", &args.name, raw, FIELDS)?;
                    require_field(tool, "reason", &args.reason, raw, FIELDS)?;
                    let project = self.require_project()?;
                    let now = self.authorize_write(ctx, &args.name, None).await?;
                    let reason = args.reason.trim();
                    self.write_result(project.archive(&args.name, Some(reason), now), |name| {
                        format!(
                            "archived {name:?} (reason: {})",
                            truncate_args(reason, ERROR_BYTES)
                        )
                    })
                }
            }
        })
    }
}

impl MemoryTool {
    fn recall(&self, ctx: &ExecContext, raw: &str) -> Result<String, ToolError> {
        const FIELDS: &[&str] = &["name", "query"];
        let args: RecallArgs = unmarshal_strict(self.name(), raw, FIELDS)?;
        let (field, value) = match (args.name, args.query) {
            (Some(name), None) => ("name", name),
            (None, Some(query)) => ("query", query),
            _ => {
                return Err(ToolError::InvalidArgs(
                    "memory_recall: provide exactly one of 'name' or 'query'".into(),
                ));
            }
        };
        require_field(self.name(), field, &value, raw, FIELDS)?;
        let Some(project) = &self.shared.project else {
            return Ok(UNAVAILABLE.into());
        };
        if field == "query" {
            return Ok(search(project, &value));
        }
        let Some(entry) = project.get(&value) else {
            return Ok(format!(
                "memory: no entry named {:?}",
                truncate_args(&value, ERROR_BYTES)
            ));
        };
        let mut body = serde_json::to_string_pretty(&entry)
            .map_err(|err| ToolError::Execution(format!("memory_recall: {err}")))?;
        if ctx.workflow() != Workflow::PlanAnalyze && !ctx.is_cancelled() {
            let now = (self.shared.clock)();
            let touched = ctx
                .policy()
                .allow_automatic_effect(|| {
                    (!ctx.is_cancelled()).then(|| project.touch_recall(&value, now))
                })
                .flatten();
            if let Some(Err(err)) = touched {
                let _ = write!(
                    body,
                    "\n\n(warning: failed to update recall metadata: {})",
                    truncate_args(&err.to_string(), ERROR_BYTES)
                );
            }
        }
        Ok(body)
    }

    fn require_project(&self) -> Result<&ProjectMemory, ToolError> {
        self.shared
            .project
            .as_deref()
            .ok_or_else(|| ToolError::Execution(format!("{}: {UNAVAILABLE}", self.name())))
    }

    async fn authorize_write(
        &self,
        ctx: &ExecContext,
        name: &str,
        tagline: Option<&str>,
    ) -> Result<i64, ToolError> {
        ensure_active(ctx, self.name())?;
        let action = Action {
            kind: Kind::MemoryRemember,
            path: None,
            command: None,
            read_only: false,
            display: Display {
                memory_name: Some(truncate_args(name, ERROR_BYTES)),
                memory_tagline: tagline.map(|value| truncate_args(value, ERROR_BYTES)),
                ..Display::default()
            },
        };
        let approve = ctx.policy().authorize_effect(&action);
        let permit = if let Some(signal) = ctx.cancel() {
            tokio::select! {
                biased;
                () = signal.cancelled() => return Err(ToolError::Cancelled(self.name().into())),
                approval = approve => approval?,
            }
        } else {
            approve.await?
        };
        let now = (self.shared.clock)();
        ensure_active(ctx, self.name())?;
        permit.verify()?;
        Ok(now)
    }

    fn state_error(&self, err: MemoryError) -> ToolError {
        ToolError::Execution(format!(
            "{}: {}",
            self.name(),
            truncate_args(&err.to_string(), ERROR_BYTES)
        ))
    }

    fn write_result(
        &self,
        result: Result<Entry, MemoryError>,
        success: impl FnOnce(&str) -> String,
    ) -> Result<String, ToolError> {
        match result {
            Ok(entry) => Ok(success(&truncate_args(&entry.name, ERROR_BYTES))),
            Err(MemoryError::NotFound(name)) => Ok(format!(
                "{}: entry {:?} not found",
                self.name(),
                truncate_args(&name, ERROR_BYTES)
            )),
            Err(err) => Err(self.state_error(err)),
        }
    }
}

fn require_field(
    tool: &str,
    field: &str,
    value: &str,
    raw: &str,
    valid: &[&str],
) -> Result<(), ToolError> {
    if value.trim().is_empty() {
        return Err(missing_field(tool, field, raw, valid));
    }
    Ok(())
}

fn ensure_active(ctx: &ExecContext, tool: &str) -> Result<(), ToolError> {
    if ctx.is_cancelled() {
        return Err(ToolError::Cancelled(tool.into()));
    }
    Ok(())
}

fn search(project: &ProjectMemory, query: &str) -> String {
    let lowercase = query.to_lowercase();
    let entries = project.entries();
    let matches = entries.iter().filter(|entry| {
        !entry.is_stale()
            && (entry.tagline.to_lowercase().contains(&lowercase)
                || entry
                    .tags
                    .iter()
                    .any(|tag| tag.to_lowercase().contains(&lowercase)))
    });
    let count = matches.clone().count();
    let query = truncate_args(query, ERROR_BYTES);
    if count == 0 {
        return format!("memory: no entries matching {query:?}");
    }
    let mut summary = format!("memory: {count} entry(ies) matching {query:?}:\n\n");
    for entry in matches {
        let name = truncate_args(&entry.name, ERROR_BYTES);
        let tagline = truncate_args(&entry.tagline, ERROR_BYTES);
        let _ = writeln!(summary, "  {name}: {tagline}");
        if !entry.tags.is_empty() {
            let tags = truncate_args(&entry.tags.join(", "), ERROR_BYTES);
            let _ = writeln!(summary, "    tags: [{tags}]");
        }
        if summary.len() > SUMMARY_BYTES {
            return truncate_args(summary.trim_end(), SUMMARY_BYTES);
        }
    }
    summary.trim_end().into()
}
