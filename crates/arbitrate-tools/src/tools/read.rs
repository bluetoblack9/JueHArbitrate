//! Line-numbered reads and whole-file observation.

use std::fmt::Write as _;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;

use super::file_query::{authorize_read, check_cancelled};
use crate::cancel::ExecContext;
use crate::fsobserve::{Store, Token};
use crate::permission::{ReadNode, verify_file_scope};
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, floor_char_boundary, missing_field,
    unmarshal_strict,
};

const SCHEMA: &str = r#"{"type":"object","properties":{"path":{"type":"string"},"offset":{"type":"integer","minimum":1},"limit":{"type":"integer","minimum":1,"maximum":200}},"required":["path"],"additionalProperties":false}"#;
const FIELDS: &[&str] = &["path", "offset", "limit"];
const OUTPUT_LIMIT: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    #[serde(default)]
    path: String,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    limit: usize,
}

pub struct ReadFile {
    store: Arc<Store>,
    max_lines: usize,
    whole_bytes: u64,
}

impl ReadFile {
    pub fn new(store: Arc<Store>, max_lines: usize, whole_bytes: u64) -> Self {
        Self {
            store,
            max_lines,
            whole_bytes,
        }
    }

    async fn run(&self, ctx: &ExecContext, raw: &str) -> Result<String, ToolError> {
        let args: Args = unmarshal_strict("read", raw, FIELDS)?;
        if args.path.is_empty() {
            return Err(missing_field("read", "path", raw, FIELDS));
        }
        if args.limit > self.max_lines {
            return Err(ToolError::InvalidArgs(format!(
                "read: limit must be at most {}",
                self.max_lines
            )));
        }
        let (target, permit) = authorize_read(ctx, Path::new(&args.path)).await?;
        let boundary = target.read_boundary(&permit)?;
        match target.open_read_node(boundary)? {
            ReadNode::Directory(dir) => {
                let mut entries = dir.entries(boundary)?;
                entries.retain(|e| !e.name.to_string_lossy().starts_with('.'));
                entries.sort_by(|a, b| (!a.is_dir, &a.name).cmp(&(!b.is_dir, &b.name)));
                let mut output = format!("{} (directory)\n", target.physical().display());
                for entry in entries {
                    check_cancelled(ctx)?;
                    let name = entry.name.to_string_lossy();
                    let line = if entry.is_dir {
                        format!("{name}/\n")
                    } else {
                        format!("{name}  {} B\n", entry.size)
                    };
                    if output.len() + line.len() > OUTPUT_LIMIT - 256 {
                        output.push_str("… directory output elided\n");
                        break;
                    }
                    output.push_str(&line);
                }
                output.push_str("\nUse list_dir for recursion or hidden entries.\n");
                permit.verify()?;
                dir.verify_scope(boundary)?;
                Ok(output)
            }
            ReadNode::File { file, identity } => {
                let offset = args.offset.max(1);
                let limit = if identity.size <= self.whole_bytes {
                    usize::MAX
                } else if args.limit == 0 {
                    self.max_lines
                } else {
                    args.limit
                };
                let page = render_page(
                    ctx,
                    &mut BufReader::new(&file),
                    target.physical(),
                    offset,
                    limit,
                )?;
                check_cancelled(ctx)?;
                permit.verify()?;
                verify_file_scope(&file, boundary)?;
                let after = Token::from_file(&file).map_err(read_error)?;
                let before = Token::from_identity(identity);
                if page.eof && offset == 1 && before.matches(&after) {
                    if page.elided {
                        self.store.note_elided_token(target.physical(), after);
                    } else {
                        self.store.observe_token(target.physical(), after);
                    }
                }
                Ok(page.output)
            }
        }
    }
}

impl Tool for ReadFile {
    fn name(&self) -> &str {
        "read"
    }
    fn description(&self) -> &str {
        "Read text with line numbers, or list a directory's immediate entries."
    }
    fn schema_json(&self) -> &str {
        SCHEMA
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn plan_analyze_check(&self, _: &str) -> PlanAnalyzeDecision {
        PlanAnalyzeDecision::DelegateToToolCheck
    }
    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(self.run(ctx, raw))
    }
}

struct Page {
    output: String,
    eof: bool,
    elided: bool,
}

fn render_page(
    ctx: &ExecContext,
    reader: &mut impl BufRead,
    path: &Path,
    offset: u64,
    limit: usize,
) -> Result<Page, ToolError> {
    let mut line_no = 0u64;
    let mut emitted = 0;
    let mut line_elided = false;
    let mut body = String::new();
    let mut removed = 0usize;
    let eof = loop {
        let Some((line, skipped)) = text_line(ctx, reader)? else {
            break true;
        };
        line_no += 1;
        if line_no < offset {
            continue;
        }
        if emitted == limit {
            break false;
        }
        emitted += 1;
        let _ = write!(body, "{line_no:6}\t{line}");
        if skipped > 0 {
            line_elided = true;
            let _ = write!(body, " … [{skipped} bytes of this line elided]");
        }
        body.push('\n');
        if body.len() > OUTPUT_LIMIT {
            removed += trim_middle(&mut body);
        }
    };
    let mut output = format!(
        "{} (from line {offset}, {emitted} lines emitted",
        path.display()
    );
    if eof {
        let _ = write!(output, ", EOF at line {line_no}");
    } else {
        let _ = write!(output, ", TRUNCATED — continue with offset={line_no}");
    }
    output.push_str(")\n");
    if output.len() + body.len() > OUTPUT_LIMIT || removed != 0 {
        removed += trim_middle(&mut body);
        let head = floor_char_boundary(&body, 8 * 1024);
        output.push_str(&body[..head]);
        let _ = writeln!(output, "\n… [read output elided: {removed} bytes removed]");
        output.push_str(&body[head..]);
    } else {
        output.push_str(&body);
    }
    Ok(Page {
        output,
        eof,
        elided: line_elided || removed != 0,
    })
}

fn trim_middle(body: &mut String) -> usize {
    let head = floor_char_boundary(body, 8 * 1024);
    let tail = floor_char_boundary(body, body.len().saturating_sub(24 * 1024));
    if head < tail {
        body.drain(head..tail);
    }
    tail.saturating_sub(head)
}

fn text_line(
    ctx: &ExecContext,
    reader: &mut impl BufRead,
) -> Result<Option<(String, usize)>, ToolError> {
    const MAX_LINE: usize = 1024;
    let mut size = 0usize;
    let mut prefix = Vec::new();
    let mut leftover = Vec::new();
    let mut last = None;
    loop {
        check_cancelled(ctx)?;
        let bytes = reader.fill_buf().map_err(read_error)?;
        if bytes.is_empty() {
            if size == 0 {
                return Ok(None);
            }
            break;
        }
        let newline = bytes.iter().position(|&b| b == b'\n');
        let fragment = &bytes[..newline.unwrap_or(bytes.len())];
        if fragment.contains(&0) {
            return Err(binary());
        }
        if !fragment.is_empty() {
            last = fragment.last().copied();
        }
        size += fragment.len();
        let take = fragment.len().min(MAX_LINE - prefix.len());
        prefix.extend_from_slice(&fragment[..take]);
        if leftover.is_empty() {
            leftover = trailing_utf8(fragment)?;
        } else {
            leftover.extend_from_slice(fragment);
            leftover = trailing_utf8(&leftover)?;
        }
        let consumed = fragment.len() + usize::from(newline.is_some());
        reader.consume(consumed);
        if newline.is_some() {
            break;
        }
    }
    if !leftover.is_empty() {
        return Err(binary());
    }
    if last == Some(b'\r') {
        size -= 1;
    }
    prefix.truncate(size);
    if let Err(error) = std::str::from_utf8(&prefix) {
        prefix.truncate(error.valid_up_to());
    }
    let skipped = size - prefix.len();
    Ok(Some((
        String::from_utf8(prefix).expect("validated UTF-8 prefix"),
        skipped,
    )))
}

fn trailing_utf8(bytes: &[u8]) -> Result<Vec<u8>, ToolError> {
    match std::str::from_utf8(bytes) {
        Ok(_) => Ok(Vec::new()),
        Err(err) if err.error_len().is_none() => Ok(bytes[err.valid_up_to()..].to_vec()),
        Err(_) => Err(binary()),
    }
}

fn read_error(err: std::io::Error) -> ToolError {
    ToolError::Execution(format!("read: {err}"))
}

fn binary() -> ToolError {
    ToolError::Execution(
        "read: target is binary or invalid UTF-8; use a format-specific tool".into(),
    )
}
