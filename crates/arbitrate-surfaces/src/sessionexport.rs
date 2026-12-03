//! Pure, deterministic Markdown exporter for persisted `Session` transcripts.

use std::collections::HashMap;
use std::fmt::Write as _;

use arbitrate_core::types::{FilePart, ImagePart, Message};
use arbitrate_state::atomic::format_rfc3339_utc;
use arbitrate_state::session::Session;
use serde_json::Value;

const ARGS_MAX: usize = 160;
const ARG_VALUE_MAX: usize = 60;
const ARGS_KEYS_MAX: usize = 3;
const RESULT_MAX: usize = 200;
const ASSET_REF_MAX: usize = 120;

/// Renders a session transcript to deterministic Markdown.
pub fn render(sess: &Session) -> String {
    let mut out = String::new();
    write_header(&mut out, sess);
    let names = tool_names(&sess.messages);
    for msg in &sess.messages {
        write_message(&mut out, msg, &names);
    }
    out
}

/// Renders an optional session transcript, returning an empty string for `None`.
pub fn render_opt(sess: Option<&Session>) -> String {
    match sess {
        Some(s) => render(s),
        None => String::new(),
    }
}

fn write_header(out: &mut String, sess: &Session) {
    let _ = writeln!(out, "# arbitrate session {}\n", sess.id);
    let _ = writeln!(out, "- **Model**: {}", sess.model);
    let _ = writeln!(
        out,
        "- **Created**: {}",
        format_rfc3339_utc(sess.created_at)
    );
    let _ = writeln!(
        out,
        "- **Updated**: {}",
        format_rfc3339_utc(sess.updated_at)
    );
    if !sess.cwd.is_empty() {
        let _ = writeln!(out, "- **CWD**: {}", sess.cwd);
    }
    if !sess.parent_id.is_empty() {
        let _ = writeln!(out, "- **Branched from**: {}", sess.parent_id);
    }
    let _ = writeln!(
        out,
        "- **Turns**: {} · **Tool calls**: {}",
        sess.turns, sess.tool_calls
    );
    if sess.usage.total_tokens > 0 {
        let _ = write!(
            out,
            "- **Tokens**: prompt {} · completion {} · total {}",
            comma_i64(sess.usage.prompt_tokens),
            comma_i64(sess.usage.completion_tokens),
            comma_i64(sess.usage.total_tokens)
        );
        if sess.usage.prompt_cache_hit_tokens > 0 {
            let _ = write!(
                out,
                " · cache hit {}",
                comma_i64(sess.usage.prompt_cache_hit_tokens)
            );
        }
        out.push('\n');
    }
    out.push('\n');
    if !sess.system_prompt.is_empty() {
        let _ = writeln!(
            out,
            "<details>\n<summary>System prompt · {} chars</summary>\n",
            comma_u64(sess.system_prompt.chars().count() as u64)
        );
        out.push_str(&sess.system_prompt);
        if !sess.system_prompt.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("\n</details>\n\n");
    }
}

fn tool_names(msgs: &[Message]) -> HashMap<&str, &str> {
    let mut names = HashMap::new();
    for msg in msgs {
        for tc in &msg.tool_calls {
            if !tc.id.is_empty() {
                names.insert(tc.id.as_str(), tc.name.as_str());
            }
        }
    }
    names
}

fn write_message(out: &mut String, msg: &Message, names: &HashMap<&str, &str>) {
    match msg.role.as_str() {
        "user" => {
            out.push_str("---\n\n## User\n\n");
            if msg.content.is_empty() && msg.images.is_empty() && msg.files.is_empty() {
                out.push_str("*(empty)*\n\n");
                return;
            }
            write_content(out, &msg.content);
            write_images(out, &msg.images);
            write_files(out, &msg.files);
        }
        "assistant" => {
            out.push_str("---\n\n## Assistant\n\n");
            if msg.content.is_empty()
                && msg.reasoning_content.is_empty()
                && msg.tool_calls.is_empty()
            {
                out.push_str("*(empty)*\n\n");
                return;
            }
            if !msg.reasoning_content.is_empty() {
                write_fence(out, "thinking", &msg.reasoning_content);
            }
            write_content(out, &msg.content);
            for tc in &msg.tool_calls {
                let summary = summarize_args(&tc.arguments);
                if summary.is_empty() {
                    let _ = writeln!(out, "- **{}**", tc.name);
                } else {
                    let _ = writeln!(out, "- **{}** · `{summary}`", tc.name);
                }
            }
            if !msg.tool_calls.is_empty() {
                out.push('\n');
            }
        }
        "tool" => {
            let name = if !msg.name.is_empty() {
                msg.name.as_str()
            } else {
                names
                    .get(msg.tool_call_id.as_str())
                    .copied()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("tool")
            };
            if msg.tool_call_id.is_empty() {
                let _ = writeln!(out, "---\n\n## Tool · {name}\n");
            } else {
                let _ = writeln!(out, "---\n\n## Tool · {name} ({})\n", msg.tool_call_id);
            }
            write_tool_result(out, &msg.content);
        }
        "system" => {
            out.push_str("---\n\n## System\n\n");
            write_content(out, &msg.content);
        }
        role => {
            let _ = writeln!(out, "---\n\n## {role}\n");
            write_content(out, &msg.content);
        }
    }
}

fn write_content(out: &mut String, content: &str) {
    if content.is_empty() {
        return;
    }
    out.push_str(content);
    if !content.ends_with('\n') {
        out.push('\n');
    }
    out.push('\n');
}

fn write_images(out: &mut String, images: &[ImagePart]) {
    for img in images {
        let _ = writeln!(out, "*[image: {}]*\n", format_image_ref(img));
    }
}

fn write_files(out: &mut String, files: &[FilePart]) {
    for file in files {
        let _ = writeln!(out, "*[file: {}]*\n", format_file_ref(file));
    }
}

fn format_image_ref(img: &ImagePart) -> String {
    if !img.asset.is_empty() {
        return truncate(&img.asset, ASSET_REF_MAX);
    }
    if let Some(rest) = strip_ascii_prefix_ignore_case(img.url.trim_ascii_start(), "data:") {
        // Everything after `,` is payload; only inspect the header before `;` with strict MIME validation.
        let mime = rest
            .split_once(',')
            .map(|(header, _)| header.split(';').next().unwrap_or_default())
            .filter(|mime| valid_display_mime(mime));
        return match mime {
            Some(mime) => format!("(inline data: {mime})"),
            None => "(inline data)".to_string(),
        };
    }
    if !img.url.is_empty() {
        return truncate(&img.url, ASSET_REF_MAX);
    }
    "(unnamed)".to_string()
}

fn format_file_ref(file: &FilePart) -> String {
    if !file.asset.is_empty() {
        return truncate(&file.asset, ASSET_REF_MAX);
    }
    if !file.file_id.is_empty() {
        return truncate(&file.file_id, ASSET_REF_MAX);
    }
    "(unnamed)".to_string()
}

fn strip_ascii_prefix_ignore_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let (head, rest) = value.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(rest)
}

fn valid_display_mime(mime: &str) -> bool {
    fn valid_component(component: &str) -> bool {
        component
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && component
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&byte))
    }

    mime.len() <= 64
        && mime
            .split_once('/')
            .is_some_and(|(kind, subtype)| valid_component(kind) && valid_component(subtype))
}

fn write_fence(out: &mut String, info: &str, content: &str) {
    let mut fence = String::from("```");
    while content.contains(&fence) {
        fence.push('`');
    }
    let _ = writeln!(out, "{fence}{info}\n{content}\n{fence}\n");
}

fn write_tool_result(out: &mut String, content: &str) {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        out.push_str("> *(empty output)*\n\n");
        return;
    }
    let folded = truncate(first_line(trimmed), RESULT_MAX);
    let total = trimmed.chars().count();
    let folded_chars = folded.chars().count();
    if total > folded_chars {
        let _ = writeln!(
            out,
            "> {folded} *(… {} chars total)*\n",
            comma_u64(total as u64)
        );
    } else {
        let _ = writeln!(out, "> {folded}\n");
    }
}

fn summarize_args(raw: &str) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) if !map.is_empty() => {
            let total_keys = map.len();
            let mut parts = Vec::with_capacity(ARGS_KEYS_MAX);
            for (k, v) in map.iter().take(ARGS_KEYS_MAX) {
                let key = escape_line_breaks(k);
                let val_raw = match v {
                    Value::String(s) => escape_line_breaks(s),
                    other => other.to_string(),
                };
                let val = truncate(&val_raw, ARG_VALUE_MAX);
                parts.push(format!("{key}={val}"));
            }
            let mut summary = parts.join(" ");
            if total_keys > ARGS_KEYS_MAX {
                let _ = write!(summary, " …(+{} more)", total_keys - ARGS_KEYS_MAX);
            }
            truncate(&summary, ARGS_MAX)
        }
        _ => truncate(&escape_line_breaks(raw.trim()), ARGS_MAX),
    }
}

fn escape_line_breaks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}

fn first_line(s: &str) -> &str {
    let line = match s.find('\n') {
        Some(idx) => &s[..idx],
        None => s,
    };
    line.strip_suffix('\r').unwrap_or(line)
}

fn truncate(s: &str, max_chars: usize) -> String {
    if max_chars <= 1 || s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn comma_u64(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (s.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn comma_i64(n: i64) -> String {
    if n < 0 {
        format!("-{}", comma_u64(n.unsigned_abs()))
    } else {
        comma_u64(n as u64)
    }
}
