use super::{
    LCandidate, PENDING_EXPIRY_SECS, PROMOTE_MIN_AGE_SECS, PROMOTE_SOURCE_THRESHOLD,
    parse_l_markdown,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingEvaluation {
    pub promoted: Vec<LCandidate>,
    pub kept: Vec<LCandidate>,
    pub dropped: Vec<LCandidate>,
}

pub fn evaluate_pending(markdown: &str, now: i64) -> PendingEvaluation {
    let mut result = PendingEvaluation {
        promoted: Vec::new(),
        kept: Vec::new(),
        dropped: Vec::new(),
    };
    for candidate in parse_l_markdown(markdown) {
        let Some(first_seen) = candidate.first_seen else {
            result.kept.push(candidate);
            continue;
        };
        if candidate
            .last_seen
            .is_some_and(|last| now.saturating_sub(last) > PENDING_EXPIRY_SECS)
        {
            result.dropped.push(candidate);
            continue;
        }
        let sources: std::collections::BTreeSet<_> = candidate
            .sources
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && !s.starts_with("session:"))
            .collect();
        if sources.len() >= PROMOTE_SOURCE_THRESHOLD
            && now.saturating_sub(first_seen) >= PROMOTE_MIN_AGE_SECS
        {
            result.promoted.push(candidate);
        } else {
            result.kept.push(candidate);
        }
    }
    result
}
