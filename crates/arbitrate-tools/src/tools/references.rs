//! Read-only semantic source references through the session's language server.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Deserializer};
use serde_json::json;

use super::file_query::{authorize_read, check_cancelled};
use crate::cancel::ExecContext;
use crate::lspclient::{
    CallOptions, LauncherFn, Location, LspError, Manager, MissingBinaryError, Position,
    ServerConfig, uri_to_path,
};
use crate::permission::{EffectPermit, PreparedTarget, ReadNode};
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, missing_field, truncate_args,
    unmarshal_strict,
};

const NAME: &str = "references";
const SOURCE_LIMIT: usize = 1024 * 1024;
const OUTPUT_LIMIT: usize = 64 * 1024;
const MAX_LOCATIONS: usize = 50;
const SNIPPET_LIMIT: usize = 256;
const OMISSION_BUDGET: usize = 96;
const FIELDS: &[&str] = &["file", "line", "symbol", "character"];
const SCHEMA: &str = r#"{
  "type":"object",
  "properties":{
    "file":{"type":"string","description":"Source file relative to the project, or an absolute path."},
    "line":{"type":"integer","minimum":1,"description":"1-based source line."},
    "symbol":{"type":"string","description":"Look up the first occurrence of this symbol on the line."},
    "character":{"type":"integer","minimum":1,"description":"1-based UTF-16 column. Overrides symbol position when supplied."}
  },
  "required":["file","line"],"anyOf":[{"required":["symbol"]},{"required":["character"]}],
  "additionalProperties":false
}"#;

pub struct References {
    manager: Arc<Manager>,
    timeout: Duration,
}

impl References {
    pub fn new(manager: Arc<Manager>) -> Self {
        Self::with_timeout(manager, Duration::from_secs(30))
    }

    pub fn with_timeout(manager: Arc<Manager>, timeout: Duration) -> Self {
        Self { manager, timeout }
    }

    async fn query(&self, ctx: &ExecContext, raw: &str) -> Result<String, ToolError> {
        let args: Args = unmarshal_strict(NAME, raw, FIELDS)?;
        if args.file.trim().is_empty() {
            return Err(missing_field(NAME, "file", raw, FIELDS));
        }
        if args.line == 0 {
            return Err(ToolError::InvalidArgs(
                "references: line must be 1-based".into(),
            ));
        }
        if args.character == Some(0) || (args.character.is_none() && args.symbol.trim().is_empty())
        {
            return Err(ToolError::InvalidArgs(
                "references: provide a symbol or a 1-based character".into(),
            ));
        }
        let (target, permit) = authorize_read(ctx, Path::new(&args.file)).await?;
        let read_ctx = ctx.clone();
        let (target, permit, args, content, position) = tokio::task::spawn_blocking(move || {
            let boundary = target.read_boundary(&permit)?;
            let content = read_source(&read_ctx, &target, &permit, boundary)?;
            let position = args.position_in(&content)?;
            Ok::<_, ToolError>((target, permit, args, content, position))
        })
        .await
        .map_err(|_| ToolError::Execution("references: source reader failed".into()))??;

        check_cancelled(ctx)?;
        permit.verify()?;
        let opts = CallOptions {
            timeout: Some(self.timeout),
            cancel: ctx.cancel().cloned(),
        };
        let result = self
            .manager
            .references(target.physical(), &content, position, &opts)
            .await;
        check_cancelled(ctx)?;
        permit.verify()?;
        let locations = match result {
            Ok(locations) => locations,
            Err(LspError::Cancelled) => return Err(ToolError::Cancelled(NAME.into())),
            Err(err) => return Ok(fallback(&err)),
        };

        let format_ctx = ctx.clone();
        tokio::task::spawn_blocking(move || {
            let result = format_locations(&format_ctx, permit.cwd(), &args, locations)?;
            permit.verify()?;
            Ok(result)
        })
        .await
        .map_err(|_| ToolError::Execution("references: result formatter failed".into()))?
    }
}

fn fallback(error: &LspError) -> String {
    let reason = match error {
        LspError::MissingBinary(_) => "missing_binary",
        LspError::UnsupportedLanguage(_) => "unsupported_language",
        LspError::Timeout => "timeout",
        _ => "server_error",
    };
    json!({
        "tool": NAME,
        "status": "fallback",
        "reason": reason,
        "message": truncate_args(&error.to_string(), 512),
        "fallback": "grep",
    })
    .to_string()
}

impl Tool for References {
    fn name(&self) -> &str {
        NAME
    }
    fn description(&self) -> &str {
        "Find semantic references to a Go, Python, or TypeScript/JavaScript symbol. Returns source locations and available line snippets."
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
        Box::pin(self.query(ctx, raw))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    #[serde(default)]
    file: String,
    #[serde(default)]
    line: u32,
    #[serde(default)]
    symbol: String,
    #[serde(default, deserialize_with = "present_character")]
    character: Option<u32>,
}

fn present_character<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    u32::deserialize(d).map(Some)
}

impl Args {
    fn position_in(&self, content: &str) -> Result<Position, ToolError> {
        let line = self.line - 1;
        let source_line = content.split('\n').nth(line as usize).ok_or_else(|| {
            ToolError::InvalidArgs("references: line is outside the source file".into())
        })?;
        let source_line = source_line.strip_suffix('\r').unwrap_or(source_line);
        let character = if let Some(character) = self.character {
            let index = character - 1;
            let boundaries = source_line.chars().scan(0, |offset, ch| {
                *offset += ch.len_utf16() as u32;
                Some(*offset)
            });
            if index != 0 && !boundaries.into_iter().any(|col| col == index) {
                return Err(ToolError::InvalidArgs(
                    "references: character is outside a valid UTF-16 boundary on the line".into(),
                ));
            }
            index
        } else {
            let index = source_line.find(&self.symbol).ok_or_else(|| {
                ToolError::InvalidArgs("references: symbol does not appear on this line".into())
            })?;
            source_line[..index].encode_utf16().count() as u32
        };
        Ok(Position { line, character })
    }

    fn label(&self) -> String {
        if self.symbol.is_empty() {
            format!(
                "{}:{}:{}",
                one_line(&truncate_args(&self.file, 200)),
                self.line,
                self.character.unwrap_or(1)
            )
        } else {
            one_line(&truncate_args(&self.symbol, 200))
        }
    }
}

fn read_source(
    ctx: &ExecContext,
    target: &PreparedTarget,
    permit: &EffectPermit,
    boundary: Option<&Path>,
) -> Result<String, ToolError> {
    check_cancelled(ctx)?;
    let node = target.open_read_node(boundary)?;
    let ReadNode::File { file, identity } = &node else {
        return Err(ToolError::Execution(
            "references: expected a regular source file".into(),
        ));
    };
    if identity.size > SOURCE_LIMIT as u64 {
        return Err(ToolError::Execution(
            "references: source file exceeds 1 MiB".into(),
        ));
    }
    let mut reader = file.take((SOURCE_LIMIT + 1) as u64);
    let mut bytes = Vec::with_capacity(identity.size as usize);
    let mut chunk = [0; 8192];
    loop {
        check_cancelled(ctx)?;
        let count = reader.read(&mut chunk).map_err(|err| {
            ToolError::Execution(format!(
                "references: could not read source ({})",
                err.kind()
            ))
        })?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
        if bytes.len() > SOURCE_LIMIT {
            return Err(ToolError::Execution(
                "references: source file exceeds 1 MiB".into(),
            ));
        }
    }
    node.verify_scope(boundary)?;
    permit.verify()?;
    String::from_utf8(bytes)
        .map_err(|_| ToolError::Execution("references: source file must be UTF-8".into()))
}

struct DisplayLocation {
    path: Option<PathBuf>,
    line: usize,
    position: String,
    snippet: Option<String>,
}

fn format_locations(
    ctx: &ExecContext,
    cwd: &Path,
    args: &Args,
    locations: Vec<Location>,
) -> Result<String, ToolError> {
    check_cancelled(ctx)?;
    let label = args.label();
    if locations.is_empty() {
        return Ok(format!("no references to {label}"));
    }
    let count = locations.len();
    let header = format!("{count} reference(s) to {label}:");
    let mut used = header.len();
    let mut displayed = Vec::new();
    for loc in locations.into_iter().take(MAX_LOCATIONS) {
        // Escaping a result into one line must not allocate for an oversized URI.
        if loc.uri.len() > 3 * OUTPUT_LIMIT {
            break;
        }
        let path = uri_to_path(&loc.uri).ok();
        let shown = match path.as_deref() {
            Some(path) if !path.components().any(|part| part == Component::ParentDir) => {
                path.strip_prefix(cwd).unwrap_or(path).to_string_lossy()
            }
            Some(path) => path.to_string_lossy(),
            None => loc.uri.as_str().into(),
        };
        let start = loc.range.start;
        let position = format!(
            "  {}:{}:{}",
            one_line(&shown),
            u64::from(start.line) + 1,
            u64::from(start.character) + 1
        );
        if used + 1 + position.len() + OMISSION_BUDGET > OUTPUT_LIMIT {
            break;
        }
        used += 1 + position.len();
        displayed.push(DisplayLocation {
            path,
            line: start.line as usize,
            position,
            snippet: None,
        });
    }

    let mut by_file: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    for (index, loc) in displayed.iter().enumerate() {
        if let Some(path) = &loc.path
            && path.is_absolute()
        {
            by_file.entry(path.clone()).or_default().push(index);
        }
    }
    for (path, mut indices) in by_file {
        check_cancelled(ctx)?;
        let Ok(target) = ctx.policy().prepare_path(&path) else {
            continue;
        };
        let Ok(permit) = ctx.policy().authorize_direct_read(&target) else {
            continue;
        };
        let Ok(boundary) = target.direct_read_boundary(&permit) else {
            continue;
        };
        let Ok(content) = read_source(ctx, &target, &permit, boundary) else {
            continue;
        };
        indices.sort_unstable_by_key(|&index| displayed[index].line);
        let mut lines = content.lines().enumerate().peekable();
        for index in indices {
            let line = displayed[index].line;
            while lines.peek().is_some_and(|(next, _)| *next < line) {
                lines.next();
            }
            if let Some(&(next, text)) = lines.peek()
                && next == line
                && !text.trim().is_empty()
            {
                let snippet = truncate_args(text.trim(), SNIPPET_LIMIT);
                displayed[index].snippet = Some(truncate_args(&one_line(&snippet), SNIPPET_LIMIT));
            }
        }
    }
    check_cancelled(ctx)?;
    let omitted = count - displayed.len();
    let notice = if omitted == 0 {
        String::new()
    } else {
        format!("\n... ({omitted} more omitted)")
    };
    let mut remaining = OUTPUT_LIMIT - used - notice.len();
    let mut output = header;
    for line in displayed {
        output.push('\n');
        output.push_str(&line.position);
        if let Some(snippet) = line.snippet
            && snippet.len() + 3 <= remaining
        {
            remaining -= snippet.len() + 3;
            output.push_str(" | ");
            output.push_str(&snippet);
        }
    }
    output.push_str(&notice);
    Ok(output)
}

fn one_line(value: &str) -> String {
    value
        .chars()
        .flat_map(|ch| {
            if ch.is_control() {
                ch.escape_default().collect::<Vec<_>>()
            } else {
                vec![ch]
            }
        })
        .collect()
}

/// Selects only the fixed language binaries from explicitly trusted absolute PATH directories.
pub fn trusted_launcher(path_dirs: Vec<PathBuf>) -> LauncherFn {
    let dirs: Arc<[PathBuf]> = path_dirs
        .into_iter()
        .filter(|path| path.is_absolute())
        .collect();
    Arc::new(move |language, launch| {
        let dirs = dirs.clone();
        Box::pin(async move {
            let Some(command) = resolve_executable(&dirs, language.command)
                .and_then(|path| path.into_os_string().into_string().ok())
            else {
                return Err(LspError::MissingBinary(MissingBinaryError {
                    command: language.command.into(),
                    install: language.install.into(),
                }));
            };
            let path = std::env::join_paths(dirs.iter())
                .ok()
                .and_then(|path| path.into_string().ok())
                .ok_or_else(|| LspError::Io("invalid trusted language server PATH".into()))?;
            launch.spawn_server(&ServerConfig {
                command,
                args: language.args.iter().map(|arg| (*arg).into()).collect(),
                env: vec![format!("PATH={path}")],
            })
        })
    })
}

pub(super) fn resolve_executable(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter().filter(|dir| dir.is_absolute()).find_map(|dir| {
        let path = dir.join(name);
        #[cfg(windows)]
        let path = path.with_extension("exe");
        let metadata = fs::metadata(&path).ok()?;
        if !metadata.is_file() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                return None;
            }
        }
        fs::canonicalize(path).ok()
    })
}
