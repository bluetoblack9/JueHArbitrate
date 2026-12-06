use super::{MAX_SOUL_TOKENS, TRUNC_NOTICE_BUDGET, TRUNCATION_NOTICE};

pub fn estimate_tokens(text: &str) -> usize {
    let (mut ascii, mut other) = (0, 0);
    for ch in text.chars() {
        if ch as u32 > 0x00ff {
            other += 1;
        } else {
            ascii += 1;
        }
    }
    ascii / 4 + other / 3
}

pub fn is_bullet_line(line: &str) -> bool {
    matches!(line.as_bytes(), [b'-' | b'*' | b'+', b' ', ..])
}

pub fn truncate_soul_stable(text: &str) -> String {
    truncate_markdown_bullets(text, MAX_SOUL_TOKENS, TRUNC_NOTICE_BUDGET)
}

pub fn truncate_markdown_bullets(text: &str, max_tokens: usize, notice_budget: usize) -> String {
    if estimate_tokens(text) <= max_tokens {
        return text.to_owned();
    }
    let mut preamble = Vec::new();
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in text.split('\n') {
        if is_bullet_line(line) {
            if let Some(block) = current.take() {
                blocks.push(block);
            }
            current = Some(vec![line]);
        } else if let Some(block) = current.as_mut() {
            block.push(line);
        } else {
            preamble.push(line);
        }
    }
    if let Some(block) = current {
        blocks.push(block);
    }

    let mut output = preamble.join("\n");
    if !preamble.is_empty() && !preamble.last().is_some_and(|line| line.is_empty()) {
        output.push('\n');
    }
    if estimate_tokens(&with_notice(&output)) > max_tokens {
        return fit_with_notice(&output, max_tokens);
    }
    for block in blocks {
        let candidate = if output.is_empty() || output.ends_with('\n') {
            format!("{output}{}", block.join("\n"))
        } else {
            format!("{output}\n{}", block.join("\n"))
        };
        if estimate_tokens(&candidate) > max_tokens.saturating_sub(notice_budget)
            || estimate_tokens(&with_notice(&candidate)) > max_tokens
        {
            break;
        }
        output = candidate;
    }
    with_notice(&output)
}

fn with_notice(text: &str) -> String {
    if text.is_empty() || text.ends_with('\n') {
        format!("{text}{TRUNCATION_NOTICE}")
    } else {
        format!("{text}\n{TRUNCATION_NOTICE}")
    }
}

fn fit_with_notice(text: &str, max_tokens: usize) -> String {
    let suffix = format!("\n{TRUNCATION_NOTICE}");
    let chars: Vec<char> = text.chars().collect();
    let mut low = 0;
    let mut high = chars.len();
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        let prefix: String = chars[..mid].iter().collect();
        let candidate = format!("{}{}", prefix.trim_end(), suffix);
        if estimate_tokens(&candidate) <= max_tokens {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let prefix: String = chars[..low].iter().collect();
    let candidate = format!("{}{}", prefix.trim_end(), suffix);
    if estimate_tokens(&candidate) <= max_tokens {
        candidate
    } else {
        let mut notice = TRUNCATION_NOTICE.to_owned();
        while !notice.is_empty() && estimate_tokens(&notice) > max_tokens {
            notice.pop();
        }
        notice
    }
}
