use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

const MATCH_PREFIX_CHARS: usize = 3;
static PUNCTUATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\p{P}+").expect("valid Unicode punctuation pattern"));

pub(super) fn normalize(text: &str) -> String {
    let text = PUNCTUATION.replace_all(text, "");
    let mut normalized = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.extend(word.chars().flat_map(char::to_lowercase));
    }
    normalized
}

pub(super) fn normalized_match(actual: &str, predicted: &str) -> bool {
    let actual = normalize(actual);
    let predicted = normalize(predicted);
    !actual.is_empty()
        && !predicted.is_empty()
        && (actual == predicted
            || actual.contains(prefix(&predicted, MATCH_PREFIX_CHARS))
            || predicted.contains(prefix(&actual, MATCH_PREFIX_CHARS)))
}

fn prefix(text: &str, chars: usize) -> &str {
    let end = text
        .char_indices()
        .nth(chars)
        .map_or(text.len(), |(offset, _)| offset);
    &text[..end]
}

pub(super) fn truncate(text: &str, chars: usize) -> Cow<'_, str> {
    let head = prefix(text, chars);
    if text.len() == head.len() {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(format!("{}…", head.trim()))
    }
}
