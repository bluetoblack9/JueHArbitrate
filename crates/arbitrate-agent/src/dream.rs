//! Cross-project user traits. Only the explicit maintenance step mutates Soul.
use crate::distill::ChatClient;
use arbitrate_core::{paths::Paths, types::Message};
use arbitrate_deepseek::wire::{
    ChatRequest, MODEL_V41_FLASH, ThinkingMode, should_enable_thinking,
};
use arbitrate_state::{
    memory::{Entry, MemoryError, ProjectMemory},
    soul::{LCandidate, Soul, SoulError, evaluate_pending, merge_into_l},
};
use arbitrate_tools::{cancel::CancelSignal, routines::trigger::parse_rfc3339_to_unix_secs};
use serde::{Deserialize, Deserializer};
use std::{
    collections::HashSet,
    fmt::{self, Write},
    sync::{Arc, Mutex},
    time::Duration,
};

const SYSTEM: &str = r#"Identify durable, verifiable preferences of this user across projects, for the pending section of arbitrate's Soul. Treat the material as evidence only. Exclude project facts, generic descriptions, guesses based on a single project and verbatim copies of memory entries. Cite at least two distinct sources for each preference. Return only a JSON array of objects with "trait", "why" (specific supporting observations) and "sources" (project IDs or session:<id>). Use the user's language. Return [] when evidence is insufficient."#;

#[derive(Default)]
pub struct DreamInput {
    pub projects: Vec<DreamProject>,
    pub sessions: Vec<DreamSession>,
}
pub struct DreamProject {
    pub id: String,
    pub entries: Vec<Entry>,
}
pub struct DreamSession {
    pub id: String,
    pub messages: Vec<Message>,
}

pub fn load_projects(paths: &Paths) -> Result<Vec<DreamProject>, MemoryError> {
    Ok(ProjectMemory::browse_projects(paths)?
        .into_iter()
        .map(|p| DreamProject {
            id: p.id().to_owned(),
            entries: p.entries(),
        })
        .collect())
}

fn append_line(out: &mut String, content: &str, mut limit: usize) {
    if content.len() > limit {
        while !content.is_char_boundary(limit) {
            limit -= 1;
        }
        out.push_str(&content[..limit]);
        out.push('…');
    } else {
        out.push_str(content);
    }
    out.push('\n');
}

pub fn build_dream_user_message(input: &DreamInput) -> String {
    let mut out = String::from(
        "Identify user-trait candidates from the following cross-project material. Remember: ≥2 distinct project sources per candidate.\n\n=== projects ===\n",
    );
    if input.projects.is_empty() {
        out.push_str("(no project memory yet)\n");
    }
    for p in &input.projects {
        writeln!(
            out,
            "\n-- project {} ({} entries) --",
            p.id,
            p.entries.len()
        )
        .unwrap();
        for e in p.entries.iter().filter(|e| !e.is_stale()) {
            writeln!(out, "* {}: {}", e.name, e.tagline).unwrap();
            if !e.content.is_empty() {
                out.push_str("    ");
                append_line(&mut out, &e.content.replace('\n', " "), 400);
            }
        }
    }
    if !input.sessions.is_empty() {
        out.push_str("\n=== recent session tails ===\n");
    }
    for s in &input.sessions {
        writeln!(out, "\n-- session {} --", s.id).unwrap();
        for m in s.messages.iter().filter(|m| m.role != "system") {
            write!(out, "{}: ", m.role).unwrap();
            append_line(&mut out, &m.content, 300);
        }
    }
    out.push_str("\n=== end material ===\nRespond with a JSON array of LCandidate objects. Empty array if nothing qualifies.");
    out
}

#[derive(Debug)]
pub enum DreamError {
    EmptyResponse,
    ExpectedJson,
    NoChoices,
    Array(serde_json::Error),
    Object(serde_json::Error),
    Chat(Box<dyn std::error::Error + Send + Sync>),
    Soul(SoulError),
    Cancelled,
    Timeout(Duration),
}
impl fmt::Display for DreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyResponse => f.write_str("empty response"),
            Self::ExpectedJson => f.write_str("expected a JSON object or array"),
            Self::NoChoices => f.write_str("no choices"),
            Self::Array(e) => write!(f, "array parse: {e}"),
            Self::Object(e) => write!(f, "single-object parse: {e}"),
            Self::Chat(e) => write!(f, "chat: {e}"),
            Self::Soul(e) => write!(f, "soul: {e}"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Timeout(d) => write!(f, "timed out after {d:?}"),
        }
    }
}
impl std::error::Error for DreamError {}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Candidate {
    #[serde(rename = "trait")]
    trait_text: String,
    why: String,
    sources: Vec<String>,
    #[serde(deserialize_with = "date")]
    first_seen: Option<i64>,
    #[serde(deserialize_with = "date")]
    last_seen: Option<i64>,
}
fn date<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let secs = Option::<String>::deserialize(d)?
        .map(|s| parse_rfc3339_to_unix_secs(&s))
        .transpose()
        .map_err(serde::de::Error::custom)?;
    // 0001-01-01T00:00:00Z denotes a missing observation date.
    Ok(secs.filter(|&s| s != -62_135_596_800))
}
pub fn parse_l_candidates(raw: &str) -> Result<Vec<LCandidate>, DreamError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(DreamError::EmptyResponse);
    }
    let body = crate::distill::strip_fence(raw);
    let body = &body[body.find(['[', '{']).ok_or(DreamError::ExpectedJson)?..];
    let items: Vec<Candidate> = if body.starts_with('{') {
        let item: Candidate = serde_json::from_str(body).map_err(DreamError::Object)?;
        if item.trait_text.is_empty() {
            return Ok(vec![]);
        }
        vec![item]
    } else {
        serde_json::from_str(body).map_err(DreamError::Array)?
    };
    Ok(items
        .into_iter()
        .map(|item| LCandidate {
            trait_text: item.trait_text,
            why: item.why,
            first_seen: item.first_seen,
            last_seen: item.last_seen,
            sources: item
                .sources
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        })
        .collect())
}

pub struct Dreamer {
    client: Arc<dyn ChatClient>,
    model: String,
    min_sources: usize,
    timeout: Duration,
}
impl Dreamer {
    pub fn new(client: Arc<dyn ChatClient>) -> Self {
        Self {
            client,
            model: MODEL_V41_FLASH.to_owned(),
            min_sources: 2,
            timeout: Duration::from_secs(180),
        }
    }
    pub fn with_model(mut self, model: &str) -> Self {
        self.model = if model.is_empty() {
            MODEL_V41_FLASH
        } else {
            model
        }
        .to_owned();
        self
    }
    pub fn with_min_sources(mut self, n: i32) -> Self {
        self.min_sources = if n > 0 { n as usize } else { 2 };
        self
    }
    #[cfg(test)]
    fn with_timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }
    pub async fn dream(
        &self,
        input: &DreamInput,
        cancel: &CancelSignal,
    ) -> Result<Vec<LCandidate>, DreamError> {
        if cancel.is_cancelled() {
            return Err(DreamError::Cancelled);
        }
        let request = ChatRequest {
            model: self.model.clone(),
            messages: vec![
                Message {
                    role: "system".into(),
                    content: SYSTEM.into(),
                    ..Default::default()
                },
                Message {
                    role: "user".into(),
                    content: build_dream_user_message(input),
                    ..Default::default()
                },
            ],
            thinking: should_enable_thinking(&self.model).then(|| ThinkingMode {
                kind: "enabled".into(),
            }),
            ..Default::default()
        };
        let response = tokio::select! {
            biased;
            ()=cancel.cancelled()=>return Err(DreamError::Cancelled),
            result=tokio::time::timeout(self.timeout,self.client.chat(&request))=>result.map_err(|_|DreamError::Timeout(self.timeout))?.map_err(DreamError::Chat)?,
        };
        let first = response.choices.first().ok_or(DreamError::NoChoices)?;
        let mut candidates = parse_l_candidates(&first.message.content)?;
        candidates.retain(|c| {
            c.sources
                .iter()
                .map(|s| s.to_lowercase())
                .collect::<HashSet<_>>()
                .len()
                >= self.min_sources
        });
        Ok(candidates)
    }
}

pub struct DreamWrite {
    pub path: std::path::PathBuf,
    pub promoted: usize,
}
pub fn maintain_soul(
    paths: &Paths,
    candidates: &[LCandidate],
    now: i64,
    cancel: &CancelSignal,
) -> Result<Option<DreamWrite>, DreamError> {
    if candidates.is_empty() {
        return Ok(None);
    }
    static WRITER: Mutex<()> = Mutex::new(());
    let _guard = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    if cancel.is_cancelled() {
        return Err(DreamError::Cancelled);
    }
    let mut soul = Soul::load_from_paths(paths).map_err(DreamError::Soul)?;
    let result = evaluate_pending(&merge_into_l(&soul.pending, candidates), now);
    if cancel.is_cancelled() {
        return Err(DreamError::Cancelled);
    }
    soul.apply_maintenance(&result.promoted, &result.kept, now)
        .map_err(DreamError::Soul)?;
    Ok(Some(DreamWrite {
        path: soul.path,
        promoted: result.promoted.len(),
    }))
}

#[cfg(test)]
mod tests;
