use std::collections::BTreeSet;

use crate::fs_atomic::{format_ymd_utc, parse_ymd_utc};

use super::{
    LCandidate, MAX_PENDING_TOKENS, MERGE_SIMILARITY_THRESHOLD, TRUNC_NOTICE_BUDGET,
    estimate_tokens, truncate_markdown_bullets,
};

pub fn format_l_candidates_markdown(candidates: &[LCandidate]) -> String {
    candidates
        .iter()
        .map(|candidate| {
            let mut lines = vec![format!("- **{}**", candidate.trait_text)];
            if !candidate.why.is_empty() {
                lines.push(format!("  - 来源 / why: {}", candidate.why));
            }
            let sources: BTreeSet<_> = candidate.sources.iter().filter(|s| !s.is_empty()).collect();
            if !sources.is_empty() {
                lines.push(format!(
                    "  - sources: {}",
                    sources
                        .into_iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if let Some(first_seen) = candidate.first_seen {
                lines.push(format!("  - 首次观察：{}", format_ymd_utc(first_seen)));
            }
            if let Some(last_seen) = candidate.last_seen {
                lines.push(format!("  - 最近确认：{}", format_ymd_utc(last_seen)));
            }
            lines.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn parse_l_markdown(markdown: &str) -> Vec<LCandidate> {
    let mut result = Vec::new();
    let mut current: Option<LCandidate> = None;
    for raw in markdown.lines() {
        let line = raw.trim();
        if line.starts_with("- **")
            && let Some(end) = line[4..].find("**")
        {
            if let Some(candidate) = current.take() {
                result.push(candidate);
            }
            current = Some(LCandidate {
                trait_text: line[4..4 + end].to_owned(),
                why: String::new(),
                sources: Vec::new(),
                first_seen: None,
                last_seen: None,
            });
            continue;
        }
        let Some(candidate) = current.as_mut() else {
            continue;
        };
        let Some(child) = raw.strip_prefix("  - ") else {
            continue;
        };
        if let Some(value) = child.strip_prefix("来源 / why:") {
            candidate.why = value.trim().to_owned();
        } else if let Some(value) = child.strip_prefix("sources:") {
            candidate.sources.extend(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
        } else if let Some(value) = child.strip_prefix("首次观察：") {
            candidate.first_seen = parse_ymd_utc(value.trim());
        } else if let Some(value) = child.strip_prefix("最近确认：") {
            candidate.last_seen = parse_ymd_utc(value.trim());
        }
    }
    if let Some(candidate) = current {
        result.push(candidate);
    }
    result
}

pub fn merge_into_l(existing_markdown: &str, incoming: &[LCandidate]) -> String {
    if incoming.is_empty() {
        return existing_markdown.to_owned();
    }
    let mut existing = parse_l_markdown(existing_markdown);
    for candidate in incoming {
        if let Some(old) = existing.iter_mut().find(|old| {
            trait_similarity(&old.trait_text, &candidate.trait_text) >= MERGE_SIMILARITY_THRESHOLD
        }) {
            let mut sources: BTreeSet<String> = old
                .sources
                .iter()
                .filter(|source| !source.is_empty())
                .cloned()
                .collect();
            sources.extend(
                candidate
                    .sources
                    .iter()
                    .filter(|source| !source.is_empty())
                    .cloned(),
            );
            old.sources = sources.into_iter().collect();
            if !candidate.why.is_empty() && !old.why.contains(&candidate.why) {
                old.why = if old.why.is_empty() {
                    candidate.why.clone()
                } else {
                    format!("{}; {}", old.why, candidate.why)
                };
            }
            old.first_seen = min_option(old.first_seen, candidate.first_seen);
            old.last_seen = max_option(old.last_seen, candidate.last_seen);
        } else {
            existing.push(candidate.clone());
        }
    }
    for candidate in &mut existing {
        candidate.sources = candidate
            .sources
            .iter()
            .filter(|source| !source.is_empty())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    existing.sort_by(|a, b| {
        b.sources
            .len()
            .cmp(&a.sources.len())
            .then_with(|| b.trait_text.len().cmp(&a.trait_text.len()))
            .then_with(|| a.trait_text.cmp(&b.trait_text))
    });
    let rendered = format_l_candidates_markdown(&existing);
    if estimate_tokens(&rendered) > MAX_PENDING_TOKENS {
        truncate_markdown_bullets(&rendered, MAX_PENDING_TOKENS, TRUNC_NOTICE_BUDGET)
    } else {
        rendered
    }
}

fn min_option(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}
fn max_option(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

pub fn levenshtein_chars(a: &str, b: &str) -> usize {
    let (mut a, mut b) = (a.chars().collect::<Vec<_>>(), b.chars().collect::<Vec<_>>());
    if a.len() < b.len() {
        std::mem::swap(&mut a, &mut b);
    }
    let (m, n) = (a.len(), b.len());
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0; n + 1];
    for i in 1..=m {
        curr[0] = i;
        for j in 1..=n {
            curr[j] = (prev[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev[j - 1] + usize::from(a[i - 1] != b[j - 1]));
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

pub fn trait_similarity(a: &str, b: &str) -> f64 {
    let a = normalize(a);
    let b = normalize(b);
    let wa: BTreeSet<_> = a.split_whitespace().filter(|s| !s.is_empty()).collect();
    let wb: BTreeSet<_> = b.split_whitespace().filter(|s| !s.is_empty()).collect();
    if wa.len() >= 2 && wb.len() >= 2 {
        let union = wa.union(&wb).count();
        if union == 0 {
            1.0
        } else {
            wa.intersection(&wb).count() as f64 / union as f64
        }
    } else {
        let max_len = a.chars().count().max(b.chars().count());
        if max_len == 0 {
            1.0
        } else {
            1.0 - levenshtein_chars(&a, &b) as f64 / max_len as f64
        }
    }
}

fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
