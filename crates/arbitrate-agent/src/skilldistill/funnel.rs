use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Write;

use arbitrate_core::types::Message;
use arbitrate_state::memory::IndexEntry;
use arbitrate_state::skill::{SkillSet, is_valid_skill_name};
use serde::Deserialize;

use super::JsonObject;

const MIN_MESSAGES: usize = 20;
const MIN_TOOL_CALLS: usize = 3;
pub const GREY_THRESHOLD: f64 = 0.35;
pub const REJECT_THRESHOLD: f64 = 0.60;
pub(super) const CONVERSATION_END: &str = "=== end conversation ===";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillCandidate {
    pub name: String,
    pub description: String,
    pub body: String,
    pub evidence: Vec<String>,
    pub l2_note: String,
    pub l2_grey_names: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub name: String,
    pub reason: String,
    pub stage: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateResult {
    pub pass: bool,
    pub boost: bool,
    pub detail: String,
}

pub fn mechanical_gate(history: &[Message]) -> GateResult {
    let (mut messages, mut tool_calls, mut boost) = (0, 0, false);
    for message in history.iter().filter(|message| message.role != "system") {
        messages += 1;
        tool_calls += message.tool_calls.len();
        boost |= message.content.contains("Pitfall:");
    }
    let pass = messages >= MIN_MESSAGES && tool_calls >= MIN_TOOL_CALLS;
    let mut detail = format!("{messages} messages / {tool_calls} tool calls");
    if !pass {
        write!(detail, " (need ≥{MIN_MESSAGES} / ≥{MIN_TOOL_CALLS})").unwrap();
    } else if boost {
        detail.push_str(" (pitfall signal)");
    }
    GateResult {
        pass,
        boost,
        detail,
    }
}

pub(super) fn truncate(text: &str, limit: usize) -> Cow<'_, str> {
    if text.len() <= limit {
        return Cow::Borrowed(text);
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Cow::Owned(format!("{}…", &text[..end]))
}

pub(super) fn render_conversation(history: &[Message]) -> String {
    let mut output = String::new();
    for message in history {
        match message.role.as_str() {
            "system" => {}
            "tool" => {
                writeln!(
                    output,
                    "[tool result {}]: {}",
                    message.tool_call_id,
                    truncate(&message.content, 800)
                )
                .unwrap();
            }
            _ => {
                writeln!(output, "{}: {}", message.role, message.content).unwrap();
                for call in &message.tool_calls {
                    writeln!(
                        output,
                        "  [tool call: {}({})]",
                        call.name,
                        truncate(&call.arguments, 200)
                    )
                    .unwrap();
                }
            }
        }
    }
    output
}

pub(super) fn evidence_segment(conversation: &str) -> &str {
    conversation
        .split_once(CONVERSATION_END)
        .map_or(conversation, |(before, _)| before)
}

pub fn render_transcript(history: &[Message]) -> String {
    let mut transcript = render_conversation(history);
    transcript.truncate(evidence_segment(&transcript).len());
    transcript
}

#[derive(Default, Deserialize)]
struct ModelCandidate {
    name: Option<String>,
    description: Option<String>,
    body: Option<String>,
    evidence: Option<Vec<Option<String>>>,
}

pub fn parse_skill_candidates(
    raw: &str,
) -> Result<(Vec<SkillCandidate>, Vec<Rejection>), serde_json::Error> {
    let mut raw = raw.trim();
    if let Some(fenced) = raw.strip_prefix("```") {
        raw = match fenced.split_once('\n') {
            Some((_, content)) => content.rsplit_once("```").map_or(content, |(body, _)| body),
            None => fenced,
        }
        .trim();
    }
    let raw = raw.find(['[', '{']).map_or("", |start| &raw[start..]);
    let parsed = if raw.starts_with('{') {
        vec![Some(serde_json::from_str::<JsonObject<ModelCandidate>>(
            raw,
        )?)]
    } else {
        serde_json::from_str::<Vec<Option<JsonObject<ModelCandidate>>>>(raw)?
    };

    let mut kept = Vec::new();
    let mut rejected = Vec::new();
    for item in parsed {
        let item = item.map(|object| object.0).unwrap_or_default();
        let candidate = SkillCandidate {
            name: item.name.unwrap_or_default(),
            description: item.description.unwrap_or_default(),
            body: item.body.unwrap_or_default(),
            evidence: item
                .evidence
                .unwrap_or_default()
                .into_iter()
                .map(Option::unwrap_or_default)
                .collect(),
            ..SkillCandidate::default()
        };
        let reason = if candidate.name.is_empty() {
            "missing name".into()
        } else if !is_valid_skill_name(&candidate.name) {
            format!(
                "name {:?} is not kebab-case ([a-z][a-z0-9-]*)",
                candidate.name
            )
        } else if candidate.description.trim().is_empty() {
            "missing description".into()
        } else if candidate.body.trim().is_empty() {
            "missing body".into()
        } else {
            kept.push(candidate);
            continue;
        };
        rejected.push(Rejection {
            name: if candidate.name.is_empty() {
                "(unnamed)".into()
            } else {
                candidate.name
            },
            reason,
            stage: "shape",
        });
    }
    Ok((kept, rejected))
}

pub fn verify_evidence<'a>(evidence: &'a [String], transcript: &str) -> Vec<&'a str> {
    evidence
        .iter()
        .map(|quote| quote.trim())
        .filter(|quote| !quote.is_empty() && !transcript.contains(quote))
        .collect()
}

fn trigrams(text: &str) -> HashSet<[char; 3]> {
    let chars = text
        .split_whitespace()
        .flat_map(|word| {
            // Unicode simple lowercase maps each character to exactly one character.
            word.chars()
                .map(|letter| letter.to_lowercase().next().expect("lowercase is nonempty"))
                .chain([' '])
        })
        .collect::<Vec<_>>();
    chars[..chars.len().saturating_sub(1)]
        .windows(3)
        .map(|window| [window[0], window[1], window[2]])
        .collect()
}

fn compare_trigrams(left: &HashSet<[char; 3]>, right: &str) -> f64 {
    let right = trigrams(right);
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let intersection = left.intersection(&right).count();
    intersection as f64 / (left.len() + right.len() - intersection) as f64
}

pub fn trigram_jaccard(left: &str, right: &str) -> f64 {
    compare_trigrams(&trigrams(left), right)
}

pub fn nearest_skill(description: &str, body: &str, skills: &SkillSet) -> Option<(String, f64)> {
    let candidate = trigrams(&format!("{description}\n{body}"));
    let mut best = None;
    let mut best_score = 0.0;
    for skill in skills.list() {
        let score = compare_trigrams(&candidate, &skill.description);
        if score > best_score {
            best_score = score;
            best = Some((skill.name.clone(), score));
        }
    }
    best
}

/// Returns a rejection reason or annotates a surviving grey-zone candidate.
pub fn check_novelty(
    candidate: &mut SkillCandidate,
    skills: &SkillSet,
    memory: &[IndexEntry],
) -> Option<String> {
    candidate.l2_note.clear();
    candidate.l2_grey_names.clear();
    if let Some(existing) = skills.get(&candidate.name) {
        return Some(format!(
            "name conflicts with installed skill {:?}; to improve it use `arbitrate skill update` / edit it, not a new draft",
            existing.name
        ));
    }

    let grams = trigrams(&format!("{}\n{}", candidate.description, candidate.body));
    let mut best = ("", 0.0, false);
    let mut grey = Vec::new();
    let mut record = |name, text: &str, is_memory| {
        let score = compare_trigrams(&grams, text);
        if score > best.1 {
            best = (name, score, is_memory);
        }
        if (GREY_THRESHOLD..REJECT_THRESHOLD).contains(&score) {
            grey.push(name);
        }
    };
    for skill in skills.list() {
        record(skill.name.as_str(), &skill.description, false);
    }
    for entry in memory {
        record(
            entry.name.as_str(),
            &format!("{} {}", entry.name, entry.tagline),
            true,
        );
    }

    let (name, score, is_memory) = best;
    if score >= REJECT_THRESHOLD {
        return Some(if is_memory {
            format!(
                "overlaps memory entry {name:?} (similarity {score:.2}) — this is a recorded decision (M layer), not a new skill"
            )
        } else {
            format!(
                "overlaps installed skill {name:?} (similarity {score:.2}) — same procedure already covered"
            )
        });
    }
    if score >= GREY_THRESHOLD {
        grey.sort_unstable();
        grey.dedup();
        candidate.l2_grey_names = grey.into_iter().map(str::to_owned).collect();
        candidate.l2_note =
            format!("borderline overlap with {name} (similarity {score:.2}) — review carefully");
    }
    None
}
