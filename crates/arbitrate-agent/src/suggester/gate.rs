use std::sync::LazyLock;

use regex::Regex;

const TAIL_CHARS: usize = 300;
const INTENT_PHRASES: &[&str] = &[
    "shall i",
    "should i",
    "would you",
    "do you want",
    "want me to",
    "let me know",
    "which would",
    "please confirm",
    "请告诉我",
    "需要我",
    "要不要",
    "你想",
    "希望我",
    "你需要",
];
static OPTIONS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[[A-Da-d]\]|(?-u:\b)[A-D]\)|(?-u:\b)Option\s+[A-D](?-u:\b)|选项\s*[ABCD]")
        .expect("valid choice pattern")
});

/// Returns whether the end of an assistant reply appears to invite the user's answer.
pub fn should_predict(text: &str) -> bool {
    let start = text
        .char_indices()
        .rev()
        .nth(TAIL_CHARS - 1)
        .map_or(0, |(offset, _)| offset);
    let tail = &text[start..];
    if tail.contains(['?', '？']) || OPTIONS.is_match(tail) {
        return true;
    }
    let lowercase = tail.to_lowercase();
    INTENT_PHRASES
        .iter()
        .any(|phrase| lowercase.contains(phrase))
}
