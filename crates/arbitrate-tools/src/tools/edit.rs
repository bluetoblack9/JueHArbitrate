//! Precise, previewed replacement of existing file text.

use std::io::Read;
use std::sync::Arc;

use arbitrate_core::diff;
use arbitrate_state::checkpoint::{ChangeKind, CheckpointManager};
use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

use super::file_query::check_cancelled;
use super::session_tasks::SessionTasks;
use super::snapshotter::{
    CheckpointSlot, CheckpointSource, ExistingFile, FileChange, approve_change,
};
use crate::cancel::ExecContext;
use crate::fsobserve::Store;
use crate::permission::{Action, Display, Kind};
use crate::registry::{Tool, ToolError, ToolFuture, missing_field, unmarshal_strict};

const SCHEMA: &str = r#"{"type":"object","properties":{"path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"},"expected_replacements":{"type":"integer","minimum":1,"default":1}},"required":["path","old_string","new_string"],"additionalProperties":false}"#;
const FIELDS: &[&str] = &["path", "old_string", "new_string", "expected_replacements"];
const MAX_BYTES: usize = 1024 * 1024;
const MAX_DIFF_CELLS: usize = 1_000_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    #[serde(default)]
    path: String,
    #[serde(default)]
    old_string: String,
    new_string: Option<String>,
    #[serde(default)]
    expected_replacements: i64,
}

pub struct EditFile {
    store: Arc<Store>,
    checkpoint: CheckpointSource,
    tasks: Arc<SessionTasks>,
}

impl EditFile {
    pub fn new(store: Arc<Store>, checkpoint: Option<Arc<CheckpointManager>>) -> Self {
        Self {
            store,
            checkpoint: CheckpointSource::Static(checkpoint),
            tasks: Arc::default(),
        }
    }

    pub fn with_checkpoint_slot(mut self, slot: CheckpointSlot) -> Self {
        self.checkpoint = CheckpointSource::Dynamic(slot);
        self
    }

    pub(super) fn with_session_tasks(mut self, tasks: Arc<SessionTasks>) -> Self {
        self.tasks = tasks;
        self
    }

    async fn run(&self, ctx: &ExecContext, raw: &str) -> Result<String, ToolError> {
        let args: Args = unmarshal_strict("edit", raw, FIELDS)?;
        for (name, value) in [("path", &args.path), ("old_string", &args.old_string)] {
            if value.is_empty() {
                return Err(missing_field("edit", name, raw, FIELDS));
            }
        }
        let replacement = args
            .new_string
            .ok_or_else(|| missing_field("edit", "new_string", raw, FIELDS))?;
        if args.old_string == replacement {
            return Err(ToolError::InvalidArgs(
                "edit: old_string and new_string are identical".into(),
            ));
        }
        let expected = usize::try_from(args.expected_replacements.max(1)).map_err(|_| {
            ToolError::InvalidArgs("edit: expected_replacements is too large".into())
        })?;
        check_cancelled(ctx)?;
        let target = ctx.policy().prepare_path(&args.path)?;
        let preview = ctx.policy().preflight_file_change(&target)?;
        let (mut file, identity) = target.open_read_verified()?;
        target.verify_write_handle(&file)?;
        preview.verify()?;
        let mut before = Vec::new();
        (&mut file)
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut before)
            .map_err(|error| ToolError::Execution(format!("edit: read preview: {error}")))?;
        check_cancelled(ctx)?;
        preview.verify()?;
        target.verify_write_handle(&file)?;
        if before.len() > MAX_BYTES {
            return Err(size_error());
        }
        let original = std::str::from_utf8(&before)
            .map_err(|_| ToolError::Execution("edit: file must be UTF-8 text".into()))?;
        let candidate = build_candidate(original, &args.old_string, &replacement, expected);
        preview.verify()?;
        let (updated, fallback) = candidate?;
        let cells = (diff_lines(original) + 1).saturating_mul(diff_lines(&updated) + 1);
        if cells > MAX_DIFF_CELLS {
            return Err(size_error());
        }
        let name = target
            .physical()
            .file_name()
            .expect("opened regular file")
            .to_string_lossy();
        let diff = diff::unified(original, &updated, &name);
        let action = Action {
            kind: Kind::Edit,
            path: None,
            command: None,
            read_only: false,
            display: Display {
                diff: Some(diff.clone()),
                ..Display::default()
            },
        };
        let permit = approve_change(ctx, &target, &action, &preview).await?;
        let mut output = format!(
            "edited {}: {expected} replacement(s), {} → {} bytes{fallback}",
            target.physical().display(),
            before.len(),
            updated.len()
        );
        let edit = FileChange {
            target,
            permit,
            kind: ChangeKind::Edit,
            existing: Some(ExistingFile {
                file,
                identity,
                observation: None,
                preview: Some(before),
            }),
            after: updated.into_bytes(),
        };
        if let Some(warning) = edit
            .perform(
                ctx,
                self.store.clone(),
                self.checkpoint.current(),
                &self.tasks,
            )
            .await?
        {
            output.push('\n');
            output.push_str(&warning);
        }
        if !diff.is_empty() {
            output.push_str("\n```diff\n");
            output.push_str(&diff);
            if !diff.ends_with('\n') {
                output.push('\n');
            }
            output.push_str("```");
        }
        Ok(output)
    }
}

impl Tool for EditFile {
    fn name(&self) -> &str {
        "edit"
    }
    fn description(&self) -> &str {
        "Replace a precise text fragment in an existing file."
    }
    fn schema_json(&self) -> &str {
        SCHEMA
    }
    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(self.run(ctx, raw))
    }
}

fn build_candidate(
    original: &str,
    needle: &str,
    replacement: &str,
    expected: usize,
) -> Result<(String, &'static str), ToolError> {
    if needle.len() > MAX_BYTES || replacement.len() > MAX_BYTES {
        return Err(size_error());
    }
    let exact = original.matches(needle).count();
    if exact == expected {
        return Ok((
            replace_checked(original, needle, replacement, exact, "\n")?,
            "",
        ));
    }

    let lines = normalize_eol(original);
    let line_needle = normalize_eol(needle);
    let line_replacement = normalize_eol(replacement);
    let eol = original.find(['\r', '\n']).map_or("\n", |index| {
        let suffix = &original[index..];
        if suffix.starts_with("\r\n") {
            "\r\n"
        } else if suffix.starts_with('\r') {
            "\r"
        } else {
            "\n"
        }
    });
    let normalized = lines.matches(&line_needle).count();
    let (updated, fallback) = if normalized == expected {
        (
            replace_checked(&lines, &line_needle, &line_replacement, normalized, eol)?,
            " (matched after line-ending normalisation)",
        )
    } else {
        let nfc: String = lines.nfc().collect();
        let needle_nfc: String = line_needle.nfc().collect();
        let actual = nfc.matches(&needle_nfc).count();
        if actual != expected {
            let mut message = format!(
                "edit: expected {expected} replacements; found {exact} exact, {normalized} after line-ending normalisation, {actual} after NFC"
            );
            if let Some(first) = line_needle
                .lines()
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && let Some(candidate) = lines.lines().find(|line| line.contains(first))
            {
                message.push_str("\nCandidate: ");
                message.push_str(&crate::registry::truncate_args(candidate, 240));
            }
            return Err(ToolError::Execution(message));
        }
        let replacement_nfc: String = line_replacement.nfc().collect();
        (
            replace_checked(&nfc, &needle_nfc, &replacement_nfc, actual, eol)?,
            " (matched after Unicode NFC normalisation; file rewritten in NFC)",
        )
    };
    if updated == original {
        return Err(ToolError::InvalidArgs(
            "edit: replacement produces no change".into(),
        ));
    }
    Ok((updated, fallback))
}

fn normalize_eol(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn replace_checked(
    text: &str,
    needle: &str,
    replacement: &str,
    count: usize,
    eol: &str,
) -> Result<String, ToolError> {
    let bytes = text.len() - needle.len() * count;
    let bytes = bytes.saturating_add(replacement.len().saturating_mul(count));
    if bytes > MAX_BYTES {
        return Err(size_error());
    }
    let updated = text.replace(needle, replacement);
    if eol == "\n" {
        return Ok(updated);
    }
    let extra = updated.bytes().filter(|&b| b == b'\n').count() * (eol.len() - 1);
    if bytes + extra > MAX_BYTES {
        return Err(size_error());
    }
    Ok(updated.replace('\n', eol))
}

fn diff_lines(text: &str) -> usize {
    text.bytes().filter(|&b| b == b'\n').count()
        + usize::from(!text.is_empty() && !text.ends_with('\n'))
}

fn size_error() -> ToolError {
    ToolError::Execution(
        "edit: text or diff exceeds the edit budget; make a smaller edit or use write".into(),
    )
}
