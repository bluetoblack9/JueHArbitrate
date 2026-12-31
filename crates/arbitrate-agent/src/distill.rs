//! Project memory distillation and candidate filtering.

use std::borrow::Cow;
use std::error::Error;
use std::fmt::{self, Write};
use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Arc;

use arbitrate_core::types::{ChatResponse, Message};
use arbitrate_deepseek::{
    Client,
    wire::{ChatRequest, MODEL_V41_FLASH, ThinkingMode, should_enable_thinking},
};
use arbitrate_state::memory::{Entry, MemoryError, ProjectMemory};
use arbitrate_tools::cancel::CancelSignal;
use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_CANDIDATES: NonZeroUsize = NonZeroUsize::new(3).unwrap();

const DISTILL_SYSTEM_PROMPT: &str = r#"You are a session-distillation engine.

Read the conversation of one arbitrate session. Extract project-specific,
actionable decisions worth preserving in project memory (M layer).

For each candidate:
- name: kebab-case slug, at most 40 characters
- tagline: a specific, single-line statement of the decision
- content: full rationale in at most 500 words. Explain what was decided,
  why, which alternatives were rejected, and any non-obvious constraints.
- tags: optional categories (architecture, testing, etc.)

Exclude personal preferences (the Soul layer is maintained by arbitrate -dream),
temporary session state, generic programming facts, and reverted decisions.
Respond with only a JSON array. Return [] if nothing qualifies."#;

const FILTER_SYSTEM_PROMPT: &str = r#"You are a project memory quality filter.
Compare the candidate with the existing project memory.

ACCEPT concrete, durable, project-specific decisions with rationale that add
information worth using in future sessions.
REJECT duplicate or vague decisions, temporary state, and personal preferences.
Personal preferences belong in the Soul layer maintained by arbitrate -dream.

Respond with only a JSON object with a decision of "ACCEPT" or "REJECT" and an
optional reason string."#;

type ChatError = Box<dyn Error + Send + Sync>;
pub type ChatFuture<'client> =
    Pin<Box<dyn Future<Output = Result<ChatResponse, ChatError>> + Send + 'client>>;

/// The single non-streaming operation used to distill or filter a candidate.
pub trait ChatClient: Send + Sync {
    fn chat<'client>(&'client self, request: &'client ChatRequest) -> ChatFuture<'client>;
}

impl ChatClient for Client {
    fn chat<'client>(&'client self, request: &'client ChatRequest) -> ChatFuture<'client> {
        Box::pin(async move {
            // The enclosing Distiller drops this future when its caller cancels.
            let (_source, mut cancel) = tokio::sync::watch::channel(false);
            Ok(Client::chat(self, request, &mut cancel).await?)
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub tagline: String,
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl Candidate {
    fn validate(&self) -> Result<(), DistillError> {
        if self.name.len() > 40
            || !self.name.split('-').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            })
        {
            return Err(DistillError::InvalidCandidate(
                "name must be a kebab-case slug of up to 40 characters",
            ));
        }
        if self.tagline.trim().is_empty()
            || self
                .tagline
                .contains(['\n', '\r', '\u{0085}', '\u{2028}', '\u{2029}'])
        {
            return Err(DistillError::InvalidCandidate(
                "tagline must be nonempty and single-line",
            ));
        }
        if self.content.trim().is_empty() {
            return Err(DistillError::InvalidCandidate("content must be nonempty"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum FilterDecision {
    Accept,
    Reject,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct FilterResult {
    pub decision: FilterDecision,
    pub reason: Option<String>,
}

#[derive(Debug)]
pub enum DistillError {
    Cancelled,
    Chat(ChatError),
    NoChoices,
    InvalidResponse(serde_json::Error),
    InvalidCandidate(&'static str),
    ProjectUnavailable,
    SaveDisabled,
    Save(MemoryError),
}

impl fmt::Display for DistillError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("memory distillation cancelled"),
            Self::Chat(error) => write!(formatter, "memory distillation request failed: {error}"),
            Self::NoChoices => formatter.write_str("memory distillation response has no choices"),
            Self::InvalidResponse(error) => {
                write!(formatter, "invalid memory distillation response: {error}")
            }
            Self::InvalidCandidate(detail) => {
                write!(formatter, "invalid memory candidate: {detail}")
            }
            Self::ProjectUnavailable => formatter.write_str("project memory is unavailable"),
            Self::SaveDisabled => formatter.write_str("project memory writes are disabled"),
            Self::Save(error) => write!(formatter, "failed to save memory candidate: {error}"),
        }
    }
}

impl Error for DistillError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Chat(error) => Some(error.as_ref()),
            Self::InvalidResponse(error) => Some(error),
            Self::Save(error) => Some(error),
            _ => None,
        }
    }
}

pub struct Distiller {
    client: Arc<dyn ChatClient>,
    model: String,
    max_candidates: NonZeroUsize,
}

impl Distiller {
    pub fn new(client: Arc<dyn ChatClient>) -> Self {
        Self {
            client,
            model: MODEL_V41_FLASH.into(),
            max_candidates: DEFAULT_MAX_CANDIDATES,
        }
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        let model = model.into();
        if !model.is_empty() {
            self.model = model;
        }
        self
    }

    pub fn with_max_candidates(mut self, max_candidates: NonZeroUsize) -> Self {
        self.max_candidates = max_candidates;
        self
    }

    /// Extracts candidates from a caller-owned history snapshot for later review.
    pub async fn distill(
        &self,
        history: &[Message],
        cancel: &CancelSignal,
    ) -> Result<Vec<Candidate>, DistillError> {
        let user = render_transcript(history, self.max_candidates.get());
        let content = self.chat(DISTILL_SYSTEM_PROMPT, user, cancel).await?;
        let mut candidates = parse_candidates(&content)?;
        candidates.truncate(self.max_candidates.get());
        Ok(candidates)
    }

    /// Compares a proposed observation with the current project entries.
    pub async fn filter(
        &self,
        existing: &[Entry],
        candidate: &Entry,
        cancel: &CancelSignal,
    ) -> Result<FilterResult, DistillError> {
        let user = render_filter(existing, candidate);
        let content = self.chat(FILTER_SYSTEM_PROMPT, user, cancel).await?;
        serde_json::from_str(strip_fence(content.trim())).map_err(DistillError::InvalidResponse)
    }

    async fn chat(
        &self,
        system: &str,
        user: String,
        cancel: &CancelSignal,
    ) -> Result<String, DistillError> {
        let request = ChatRequest {
            model: self.model.clone(),
            messages: vec![
                Message {
                    role: "system".into(),
                    content: system.into(),
                    ..Message::default()
                },
                Message {
                    role: "user".into(),
                    content: user,
                    ..Message::default()
                },
            ],
            thinking: should_enable_thinking(&self.model).then(|| ThinkingMode {
                kind: "enabled".into(),
            }),
            ..ChatRequest::default()
        };
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(DistillError::Cancelled),
            response = async { self.client.chat(&request).await } => response.map_err(DistillError::Chat)?,
        };
        if cancel.is_cancelled() {
            return Err(DistillError::Cancelled);
        }
        response
            .choices
            .into_iter()
            .next()
            .map(|choice| choice.message.content)
            .ok_or(DistillError::NoChoices)
    }
}

fn render_transcript(history: &[Message], max_candidates: usize) -> String {
    let mut out = format!(
        "Extract up to {max_candidates} candidates from this session.\n\n=== conversation ===\n"
    );
    for message in history {
        match message.role.as_str() {
            "system" => {}
            "tool" => {
                let _ = writeln!(
                    out,
                    "[tool result {}]: {}",
                    message.tool_call_id,
                    truncate_chars(&message.content, 800)
                );
            }
            role => {
                let _ = writeln!(out, "{role}: {}", message.content);
                for call in &message.tool_calls {
                    let _ = writeln!(
                        out,
                        "  [tool call: {}({})]",
                        call.name,
                        truncate_chars(&call.arguments, 200)
                    );
                }
            }
        }
    }
    out.push_str("=== end conversation ===\n\nRespond with a JSON array of candidates. Empty array if nothing qualifies.");
    out
}

fn render_filter(existing: &[Entry], candidate: &Entry) -> String {
    let mut out = String::from("Existing project memory entries:\n");
    if existing.is_empty() {
        out.push_str("(none)\n");
    }
    for entry in existing {
        let _ = writeln!(out, "- {}: {}", entry.name, entry.tagline);
        if !entry.content.is_empty() {
            let _ = writeln!(out, "  content: {}", truncate_chars(&entry.content, 300));
        }
    }
    let _ = writeln!(
        out,
        "\nNew candidate:\nname: {}\ntagline: {}\ncontent: {}",
        candidate.name, candidate.tagline, candidate.content
    );
    out
}

fn truncate_chars(text: &str, limit: usize) -> Cow<'_, str> {
    match text.char_indices().nth(limit) {
        Some((offset, _)) => Cow::Owned(format!("{}…", &text[..offset])),
        None => Cow::Borrowed(text),
    }
}

pub(crate) fn strip_fence(raw: &str) -> &str {
    if let Some(fenced) = raw.strip_prefix("```")
        && let Some((_, body)) = fenced.split_once('\n')
        && let Some((body, _)) = body.rsplit_once("```")
    {
        return body.trim();
    }
    raw
}

/// Parses the model's candidate array, also accepting a single object or a fenced JSON reply.
pub fn parse_candidates(raw: &str) -> Result<Vec<Candidate>, DistillError> {
    let raw = raw.trim();
    let json = raw.find(['[', '{']).unwrap_or(0);
    if let Some(fence) = raw.find("```") {
        // A bracket in the introduction need not start JSON. Preserve valid
        // unfenced JSON first, since content can itself include backticks.
        if json < fence {
            match parse_candidate_json(&raw[json..]) {
                Err(DistillError::InvalidResponse(_)) => {}
                result => return result,
            }
        }
        return parse_candidate_json(strip_fence(&raw[fence..]));
    }
    parse_candidate_json(&raw[json..])
}

fn parse_candidate_json(raw: &str) -> Result<Vec<Candidate>, DistillError> {
    let candidates: Vec<Candidate> = if raw.starts_with('{') {
        let candidate: Candidate =
            serde_json::from_str(raw).map_err(DistillError::InvalidResponse)?;
        if candidate.name.is_empty() {
            return Ok(Vec::new());
        }
        vec![candidate]
    } else {
        serde_json::from_str(raw).map_err(DistillError::InvalidResponse)?
    };
    for candidate in &candidates {
        candidate.validate()?;
    }
    Ok(candidates)
}

/// Persists a reviewed candidate as a confirmed project memory entry.
pub fn save_candidate(
    project: Option<&ProjectMemory>,
    save: bool,
    candidate: Candidate,
    now: i64,
    cancel: &CancelSignal,
) -> Result<Entry, DistillError> {
    if !save {
        return Err(DistillError::SaveDisabled);
    }
    let project = project.ok_or(DistillError::ProjectUnavailable)?;
    if cancel.is_cancelled() {
        return Err(DistillError::Cancelled);
    }
    candidate.validate()?;
    let mut entry = Entry::new(candidate.name, candidate.tagline, candidate.content);
    entry.tags = candidate.tags;
    project
        .add_if(entry, now, || !cancel.is_cancelled())
        .map_err(DistillError::Save)?
        .ok_or(DistillError::Cancelled)
}
