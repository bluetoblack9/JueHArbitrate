//! Bounded search over handle-verified files.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use regex::{Regex, RegexBuilder};
use serde::Deserialize;

use super::file_query::{authorize_read, check_cancelled};
use crate::cancel::ExecContext;
use crate::permission::{EffectPermit, ReadNode, verify_file_scope};
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, missing_field, unmarshal_strict,
};

const SCHEMA: &str = r#"{"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string"},"context_lines":{"type":"integer","minimum":0,"maximum":10},"fixed":{"type":"boolean"},"ignore_case":{"type":"boolean"},"max_matches":{"type":"integer","minimum":1,"maximum":200}},"required":["pattern","path"],"additionalProperties":false}"#;
const FIELDS: &[&str] = &[
    "pattern",
    "path",
    "context_lines",
    "fixed",
    "ignore_case",
    "max_matches",
];
const MAX_FILE: u64 = 2 * 1024 * 1024;
const MAX_OUTPUT: usize = 16 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    #[serde(default)]
    pattern: String,
    #[serde(default)]
    path: String,
    context_lines: Option<usize>,
    #[serde(default)]
    fixed: bool,
    #[serde(default)]
    ignore_case: bool,
    #[serde(default)]
    max_matches: usize,
}

pub struct Grep;

impl Tool for Grep {
    fn name(&self) -> &str {
        "grep"
    }
    fn description(&self) -> &str {
        "Find matching lines in a file, directory or glob."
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
        Box::pin(run(ctx, raw))
    }
}

async fn run(ctx: &ExecContext, raw: &str) -> Result<String, ToolError> {
    let args: Args = unmarshal_strict("grep", raw, FIELDS)?;
    for (field, value) in [("pattern", &args.pattern), ("path", &args.path)] {
        if value.is_empty() {
            return Err(missing_field("grep", field, raw, FIELDS));
        }
    }
    let context = args.context_lines.unwrap_or(3);
    if context > 10 || args.max_matches > 200 {
        return Err(ToolError::InvalidArgs(
            "grep: context_lines must be 0–10 and max_matches at most 200".into(),
        ));
    }
    let escaped;
    let pattern = if args.fixed {
        escaped = regex::escape(&args.pattern);
        &escaped
    } else {
        &args.pattern
    };
    let regex = RegexBuilder::new(pattern)
        .case_insensitive(args.ignore_case)
        .build()
        .map_err(|error| ToolError::InvalidArgs(format!("grep: invalid pattern: {error}")))?;
    let (root, glob) = split_glob(&args.path)?;
    let (target, permit) = authorize_read(ctx, &root).await?;
    let boundary = target.read_boundary(&permit)?;
    let mut search = Search {
        ctx,
        permit: &permit,
        boundary,
        regex,
        glob,
        context,
        remaining: if args.max_matches == 0 {
            20
        } else {
            args.max_matches
        },
        output: String::new(),
        byte_cap: false,
    };
    let node = target.open_read_node(boundary)?;
    let name = match node {
        ReadNode::File { .. } => target
            .physical()
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
        ReadNode::Directory(_) => String::new(),
    };
    let display = if root == Path::new(".") {
        Path::new("")
    } else {
        &root
    };
    search.walk(node, &name, display)?;
    permit.verify()?;
    if search.output.is_empty() {
        search.output.push_str("grep: no matches\n");
    }
    if search.byte_cap {
        search.output.push_str("… output byte limit reached\n");
    } else if search.remaining == 0 {
        search.output.push_str("… match limit reached\n");
    }
    Ok(search.output)
}

struct Search<'a> {
    ctx: &'a ExecContext,
    permit: &'a EffectPermit,
    boundary: Option<&'a Path>,
    regex: Regex,
    glob: Option<Regex>,
    context: usize,
    remaining: usize,
    output: String,
    byte_cap: bool,
}

impl Search<'_> {
    fn walk(&mut self, node: ReadNode, path: &str, display: &Path) -> Result<(), ToolError> {
        check_cancelled(self.ctx)?;
        self.permit.verify()?;
        node.verify_scope(self.boundary)?;
        match node {
            ReadNode::File { file, identity } => {
                if identity.size <= MAX_FILE
                    && self.glob.as_ref().is_none_or(|glob| glob.is_match(path))
                {
                    self.search_file(file, display)?;
                }
            }
            ReadNode::Directory(dir) => {
                let mut entries = dir.entries(self.boundary)?;
                entries.sort_by_cached_key(|entry| {
                    let mut name = entry.name.to_string_lossy().into_owned();
                    if entry.is_dir {
                        name.push('/');
                    }
                    name
                });
                for entry in entries {
                    if self.remaining == 0 || self.byte_cap {
                        break;
                    }
                    check_cancelled(self.ctx)?;
                    self.permit.verify()?;
                    let name = entry.name.to_string_lossy();
                    if name.starts_with('.') {
                        continue;
                    }
                    let relative = if path.is_empty() {
                        name.into_owned()
                    } else {
                        format!("{path}/{name}")
                    };
                    if !entry.is_dir
                        && self
                            .glob
                            .as_ref()
                            .is_some_and(|glob| !glob.is_match(&relative))
                    {
                        continue;
                    }
                    match dir.open_child(&entry.name, self.boundary) {
                        Ok(child) => self.walk(child, &relative, &display.join(&entry.name))?,
                        Err(_) => dir.verify_scope(self.boundary)?,
                    }
                }
                dir.verify_scope(self.boundary)?;
            }
        }
        Ok(())
    }

    fn search_file(&mut self, file: File, path: &Path) -> Result<(), ToolError> {
        let mut bounded = (&file).take(MAX_FILE + 1);
        let mut bytes = Vec::new();
        let mut block = [0; 8192];
        loop {
            check_cancelled(self.ctx)?;
            let Ok(count) = bounded.read(&mut block) else {
                return Ok(());
            };
            if count == 0 {
                break;
            }
            bytes.extend_from_slice(&block[..count]);
        }
        verify_file_scope(&file, self.boundary)?;
        self.permit.verify()?;
        if bytes.len() as u64 > MAX_FILE || bytes.contains(&0) {
            return Ok(());
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return Ok(());
        };
        let lines: Vec<&str> = text.lines().collect();
        let hits: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| self.regex.is_match(line).then_some(index))
            .take(self.remaining)
            .collect();
        self.remaining -= hits.len();
        let mut printed = 0;
        for &hit in &hits {
            let start = hit.saturating_sub(self.context).max(printed);
            let end = (hit + self.context + 1).min(lines.len());
            for (index, line) in lines.iter().enumerate().take(end).skip(start) {
                check_cancelled(self.ctx)?;
                let marker = if hits.binary_search(&index).is_ok() {
                    ':'
                } else {
                    '-'
                };
                let max = line.char_indices().nth(240).map_or(line.len(), |(i, _)| i);
                let suffix = if max == line.len() { "" } else { "…" };
                let row = format!(
                    "{}{marker}{}{marker}{}{suffix}\n",
                    path.display(),
                    index + 1,
                    &line[..max]
                );
                if self.output.len() + row.len() > MAX_OUTPUT - 64 {
                    self.byte_cap = true;
                    return Ok(());
                }
                self.output.push_str(&row);
            }
            printed = printed.max(end);
        }
        Ok(())
    }
}

fn split_glob(input: &str) -> Result<(PathBuf, Option<Regex>), ToolError> {
    #[cfg(windows)]
    let input = &input.replace('\\', "/");
    let Some(first) = input.find(['*', '?', '[']) else {
        return Ok((PathBuf::from(input), None));
    };
    let split = input[..first].rfind('/').map_or(0, |index| index + 1);
    let root = if split == 0 { "." } else { &input[..split] };
    let mut glob = input[split..].chars().peekable();
    let mut regex = String::from("^");
    while let Some(c) = glob.next() {
        match c {
            '*' if glob.next_if_eq(&'*').is_some() => {
                if glob.next_if_eq(&'/').is_some() {
                    regex.push_str("(?:[^/]+/)*");
                } else {
                    regex.push_str(".*");
                }
            }
            '*' => regex.push_str("[^/]*"),
            '?' => regex.push_str("[^/]"),
            '[' => {
                regex.push('[');
                if glob.next_if_eq(&'!').is_some() {
                    regex.push('^');
                }
                loop {
                    let Some(c) = glob.next() else {
                        return Err(ToolError::InvalidArgs(
                            "grep: unterminated glob class".into(),
                        ));
                    };
                    if c == '/' {
                        return Err(ToolError::InvalidArgs(
                            "grep: glob class cannot include '/'".into(),
                        ));
                    }
                    regex.push(c);
                    if c == ']' {
                        break;
                    }
                }
            }
            c => {
                if matches!(
                    c,
                    '\\' | '.' | '+' | '(' | ')' | '|' | '^' | '$' | '{' | '}' | ']' | '#'
                ) {
                    regex.push('\\');
                }
                regex.push(c);
            }
        }
    }
    regex.push('$');
    let matcher = Regex::new(&regex)
        .map_err(|e| ToolError::InvalidArgs(format!("grep: invalid glob: {e}")))?;
    Ok((PathBuf::from(root), Some(matcher)))
}
