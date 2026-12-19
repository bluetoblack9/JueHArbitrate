use std::error::Error;
use std::fmt::{self, Write};
use std::sync::Arc;

use arbitrate_core::types::Message;
use arbitrate_deepseek::wire::{
    ChatRequest, MODEL_V41_FLASH, ThinkingMode, should_enable_thinking,
};
use arbitrate_state::memory::IndexEntry;
use arbitrate_state::skill::{self, SkillError, SkillSet};
use arbitrate_tools::cancel::CancelSignal;
use serde::Deserialize;
use tokio::time::Instant;

use crate::distill::ChatClient;

use super::JsonObject;
use super::funnel::{
    CONVERSATION_END, Rejection, SkillCandidate, check_novelty, evidence_segment,
    parse_skill_candidates, render_conversation, truncate, verify_evidence,
};

pub const PROMPT_REV: &str = "skill-distill-v1";
const DEFAULT_MAX_CANDIDATES: i32 = 3;
const EXTRACT_PROMPT: &str = r#"You are a skill-distillation engine.

You will read the conversation history of one arbitrate session and extract
REPEATABLE PROCEDURES worth keeping as skill drafts — things the agent
learned to DO in this session that future sessions should follow again.
Skills are procedural knowledge ("how to do X"), not facts or decisions.

The session's existing skills (name + description) and project memory
entries are provided. A candidate that duplicates any of them is NOT
novel — do not output it.

REQUIREMENTS for every candidate:
- name: kebab-case slug, ≤40 chars (e.g. fix-tui-state-bug)
- description: MUST be a concrete when-to-use trigger ("When X
  happens, follow this"). It goes into every future session's prompt
  as the activation trigger. "Improves productivity" style filler is
  an automatic rejection.
- body: markdown with these sections:
  ## When to use (specific triggers + counter-examples)
  ## Steps (numbered; each step names the tool to call, the signal to
  watch for, and what to do when it fails — the raw material is the
  REAL tool sequence from this session, not imagined best practice)
  ## Verification (how to confirm it worked — commands/assertions
  that actually appeared in the session)
  ## References (optional; docs/outputs worth keeping)
- evidence: 1-3 VERBATIM excerpts from the transcript proving the
  procedure really happened. Copy exact spans — they are mechanically
  checked against the transcript; a candidate whose evidence cannot
  be found is discarded.

REJECT (these belong elsewhere or nowhere):
- One-off project decisions ("we chose JSONL") — that's the M memory
  layer via /distill, not a skill
- User preferences and traits — the L (soul) layer, not a skill
- Generic programming knowledge every model already has
- Anything that only makes sense inside this one session
- Anything already covered by an existing skill or memory entry above

If nothing qualifies, return []. DO NOT invent weak candidates to fill
the quota.

Respond with ONLY a JSON array of objects with keys name, description,
body, evidence. No prose, no markdown fences."#;

const FILTER_PROMPT: &str = r#"You are a skill-draft quality filter. You are given:
1. The already-installed skills (name + description)
2. The project's recorded memory entries (decisions, M layer)
3. A new skill DRAFT candidate extracted from one session

Decide: ACCEPT or REJECT.

REJECT if:
- The draft duplicates an installed skill or memory entry (same thing, different words)
- The draft is really a project decision, not a repeatable procedure
- The draft is generic knowledge any assistant already has
- The draft's when-to-use trigger is too vague to ever fire ("when writing code")

ACCEPT if:
- The draft is a concrete, repeatable procedure with a specific trigger
- Future sessions in other projects would plausibly follow it again
- Nothing installed or recorded already covers it

Respond with valid JSON only. No prose, no markdown fences:
{"decision": "ACCEPT", "reason": "..."}
{"decision": "REJECT", "reason": "duplicate of <name>"}"#;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String")]
pub enum FilterDecision {
    Accept,
    Reject,
}

impl TryFrom<String> for FilterDecision {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "ACCEPT" => Ok(Self::Accept),
            "REJECT" => Ok(Self::Reject),
            _ => Err("expected ACCEPT or REJECT"),
        }
    }
}

#[derive(Deserialize)]
struct FilterResponse {
    decision: FilterDecision,
    reason: Option<String>,
}

#[derive(Debug)]
pub enum DistillError {
    Cancelled,
    Chat(Box<dyn Error + Send + Sync>),
    NoChoices,
    InvalidResponse(serde_json::Error),
}

impl fmt::Display for DistillError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(formatter, "skill distillation cancelled"),
            Self::Chat(error) => write!(formatter, "skill distillation request failed: {error}"),
            Self::NoChoices => write!(formatter, "skill distillation response has no choices"),
            Self::InvalidResponse(error) => {
                write!(formatter, "invalid skill distillation response: {error}")
            }
        }
    }
}

impl Error for DistillError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Chat(error) => Some(error.as_ref()),
            Self::InvalidResponse(error) => Some(error),
            Self::Cancelled | Self::NoChoices => None,
        }
    }
}

pub struct Distiller {
    client: Arc<dyn ChatClient>,
    model: String,
    max_candidates: i32,
}

// The batch accounts for an interrupted call only once the client was invoked.
pub(super) struct Request<'a> {
    distiller: &'a Distiller,
    cancel: &'a CancelSignal,
    deadline: Option<Instant>,
    started: bool,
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
        self.model = if model.is_empty() {
            MODEL_V41_FLASH.into()
        } else {
            model
        };
        self
    }

    pub fn with_max_candidates(mut self, max_candidates: i32) -> Self {
        self.max_candidates = if max_candidates > 0 {
            max_candidates
        } else {
            DEFAULT_MAX_CANDIDATES
        };
        self
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub(super) fn request<'a>(
        &'a self,
        cancel: &'a CancelSignal,
        deadline: Option<Instant>,
    ) -> Request<'a> {
        Request {
            distiller: self,
            cancel,
            deadline,
            started: false,
        }
    }

    pub async fn extract(
        &self,
        history: &[Message],
        skills: &SkillSet,
        memory: &[IndexEntry],
        cancel: &CancelSignal,
    ) -> Result<(Vec<SkillCandidate>, Vec<Rejection>), DistillError> {
        self.request(cancel, None)
            .extract(history, skills, memory)
            .await
    }

    pub async fn filter(
        &self,
        candidate: &SkillCandidate,
        skills: &SkillSet,
        memory: &[IndexEntry],
        cancel: &CancelSignal,
    ) -> Result<(FilterDecision, String), DistillError> {
        self.request(cancel, None)
            .filter(candidate, skills, memory)
            .await
    }
}

impl Request<'_> {
    pub(super) fn started(&self) -> bool {
        self.started
    }

    pub(super) async fn extract(
        &mut self,
        history: &[Message],
        skills: &SkillSet,
        memory: &[IndexEntry],
    ) -> Result<(Vec<SkillCandidate>, Vec<Rejection>), DistillError> {
        let transcript = render_conversation(history);
        let mut user = format!(
            "Extract up to {} skill candidates from this session.\n\n",
            self.distiller.max_candidates
        );
        user.push_str("=== existing skills (do not duplicate) ===\n");
        write_context(
            &mut user,
            &skills.manifest(),
            "=== project memory entries M (decisions already recorded — not skills) ===",
            memory,
        );
        write!(user, "\n=== conversation ===\n{transcript}{CONVERSATION_END}\n\nRespond with a JSON array of candidates. Empty array if nothing qualifies.").unwrap();

        let raw = self.chat(EXTRACT_PROMPT, user).await?;
        let (parsed, mut rejected) =
            parse_skill_candidates(&raw).map_err(DistillError::InvalidResponse)?;
        let mut kept = Vec::new();
        let transcript = evidence_segment(&transcript);
        for mut candidate in parsed {
            let missing = verify_evidence(&candidate.evidence, transcript);
            if !missing.is_empty() {
                rejected.push(Rejection {
                    name: candidate.name,
                    reason: format!("evidence quote not found verbatim in transcript ({} of {} missing) — presumed hallucinated", missing.len(), candidate.evidence.len()),
                    stage: "evidence",
                });
            } else if let Some(reason) = check_novelty(&mut candidate, skills, memory) {
                rejected.push(Rejection {
                    name: candidate.name,
                    reason,
                    stage: "L2",
                });
            } else {
                kept.push(candidate);
            }
        }
        Ok((kept, rejected))
    }

    pub(super) async fn filter(
        &mut self,
        candidate: &SkillCandidate,
        skills: &SkillSet,
        memory: &[IndexEntry],
    ) -> Result<(FilterDecision, String), DistillError> {
        let mut user = String::from("Installed skills:\n");
        write_context(
            &mut user,
            &skills.manifest(),
            "\nProject memory entries (M layer):",
            memory,
        );
        let mut first = true;
        for name in &candidate.l2_grey_names {
            let Some(skill) = skills.get(name) else {
                continue;
            };
            if first {
                user.push_str("\nBodies of flagged similar skills:\n");
                first = false;
            }
            writeln!(user, "---\n{}", truncate(&skill.body, 1500)).unwrap();
        }
        writeln!(
            user,
            "\nNew skill draft candidate:\nname: {}\ndescription: {}\nbody:\n{}",
            candidate.name, candidate.description, candidate.body
        )
        .unwrap();
        let raw = self.chat(FILTER_PROMPT, user).await?;
        let raw = raw.trim();
        let raw = raw
            .strip_prefix("```json")
            .or_else(|| raw.strip_prefix("```"))
            .unwrap_or(raw);
        let raw = raw.strip_suffix("```").unwrap_or(raw).trim();
        let JsonObject(parsed): JsonObject<FilterResponse> =
            serde_json::from_str(raw).map_err(DistillError::InvalidResponse)?;
        Ok((parsed.decision, parsed.reason.unwrap_or_default()))
    }

    async fn chat(&mut self, system: &str, user: String) -> Result<String, DistillError> {
        let cancel = self.cancel;
        let request = ChatRequest {
            model: self.distiller.model.clone(),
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
            thinking: should_enable_thinking(&self.distiller.model).then(|| ThinkingMode {
                kind: "enabled".into(),
            }),
            ..ChatRequest::default()
        };
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(DistillError::Cancelled),
            response = async {
                // Synchronous prompt construction may have exhausted the budget.
                if cancel.is_cancelled() || self.deadline.is_some_and(|end| Instant::now() >= end) {
                    return Err(DistillError::Cancelled);
                }
                self.started = true;
                self.distiller.client.chat(&request).await.map_err(DistillError::Chat)
            } => response,
        };
        if cancel.is_cancelled() || self.deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(DistillError::Cancelled);
        }
        response?
            .choices
            .into_iter()
            .next()
            .map(|choice| choice.message.content)
            .ok_or(DistillError::NoChoices)
    }
}

fn write_context(user: &mut String, manifest: &str, memory_heading: &str, memory: &[IndexEntry]) {
    if manifest.trim().is_empty() {
        user.push_str("(none)\n");
    } else {
        user.push_str(manifest);
        if !manifest.ends_with('\n') {
            user.push('\n');
        }
    }
    writeln!(user, "{memory_heading}").unwrap();
    if memory.is_empty() {
        user.push_str("(none)\n");
    } else {
        for entry in memory {
            writeln!(user, "- {}: {}", entry.name, entry.tagline).unwrap();
        }
    }
}

pub fn render_skill_md(candidate: &SkillCandidate) -> Result<Vec<u8>, SkillError> {
    let mut output = format!("---\nname: {}\ndescription: |\n", candidate.name);
    for line in candidate.description.trim_end_matches('\n').split('\n') {
        if !line.is_empty() {
            output.push_str("  ");
            output.push_str(line);
        }
        output.push('\n');
    }
    output.push_str("version: 0.1.0-draft\nlicense: MIT\nauthor: distilled\n---\n\n");
    output.push_str(candidate.body.trim_end_matches('\n'));
    output.push('\n');

    let bytes = output.into_bytes();
    skill::parse(&bytes, &format!("draft:{}", candidate.name))?;
    Ok(bytes)
}
