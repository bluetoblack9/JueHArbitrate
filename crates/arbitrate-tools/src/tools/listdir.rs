//! Handle-relative directory listing.

use std::fmt::Write;
use std::path::Path;

use serde::Deserialize;

use super::file_query::{authorize_read, check_cancelled};
use crate::cancel::ExecContext;
use crate::permission::{EffectPermit, ReadNode, VerifiedDirectory};
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, missing_field, unmarshal_strict,
};

const SCHEMA: &str = r#"{"type":"object","properties":{"path":{"type":"string"},"depth":{"type":"integer","minimum":1,"maximum":3},"show_hidden":{"type":"boolean","default":false}},"required":["path"],"additionalProperties":false}"#;
const FIELDS: &[&str] = &["path", "depth", "show_hidden"];
const MAX_ENTRIES: usize = 500;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    #[serde(default)]
    path: String,
    #[serde(default)]
    depth: usize,
    #[serde(default)]
    show_hidden: bool,
}

pub struct ListDir;

impl Tool for ListDir {
    fn name(&self) -> &str {
        "list_dir"
    }
    fn description(&self) -> &str {
        "List directory entries by name with their type and size."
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
    let args: Args = unmarshal_strict("list_dir", raw, FIELDS)?;
    if args.path.is_empty() {
        return Err(missing_field("list_dir", "path", raw, FIELDS));
    }
    let depth = args.depth.clamp(1, 3);
    let (target, permit) = authorize_read(ctx, Path::new(&args.path)).await?;
    let boundary = target.read_boundary(&permit)?;
    let ReadNode::Directory(dir) = target.open_read_node(boundary)? else {
        return Err(ToolError::Execution(
            "list_dir: use read for regular files".into(),
        ));
    };
    let mut listing = Listing {
        ctx,
        permit: &permit,
        boundary,
        show_hidden: args.show_hidden,
        output: format!(
            "{} (depth={depth}, hidden={})\n",
            target.physical().display(),
            args.show_hidden
        ),
        count: 0,
        truncated: false,
    };
    let dirs = listing.walk(&dir, depth, "")?;
    if listing.truncated {
        let _ = writeln!(
            listing.output,
            "\n… truncated after {MAX_ENTRIES} entries — use a narrower path"
        );
    }
    if depth == 1 && dirs > 0 {
        let _ = writeln!(
            listing.output,
            "\n… {dirs} subdirectories not expanded — re-call with depth=2"
        );
    }
    permit.verify()?;
    Ok(listing.output)
}

struct Listing<'a> {
    ctx: &'a ExecContext,
    permit: &'a EffectPermit,
    boundary: Option<&'a Path>,
    show_hidden: bool,
    output: String,
    count: usize,
    truncated: bool,
}

impl Listing<'_> {
    fn walk(
        &mut self,
        dir: &VerifiedDirectory,
        depth: usize,
        indent: &str,
    ) -> Result<usize, ToolError> {
        check_cancelled(self.ctx)?;
        self.permit.verify()?;
        let mut entries = dir.entries(self.boundary)?;
        entries.sort_by(|a, b| (!a.is_dir, &a.name).cmp(&(!b.is_dir, &b.name)));
        let mut dirs = 0;
        for entry in entries {
            check_cancelled(self.ctx)?;
            let name = entry.name.to_string_lossy();
            if !self.show_hidden && name.starts_with('.') {
                continue;
            }
            if self.count == MAX_ENTRIES {
                self.truncated = true;
                break;
            }
            self.count += 1;
            if entry.is_dir {
                dirs += 1;
                let _ = writeln!(self.output, "{indent}{name}/");
                if depth > 1 {
                    match dir.open_child(&entry.name, self.boundary) {
                        Ok(ReadNode::Directory(child)) => {
                            self.walk(&child, depth - 1, &format!("{indent}  "))?;
                            if self.truncated {
                                break;
                            }
                        }
                        _ => {
                            dir.verify_scope(self.boundary)?;
                            let _ = writeln!(self.output, "{indent}  (unreadable)");
                        }
                    }
                }
            } else {
                let _ = writeln!(self.output, "{indent}{name}  {} B", entry.size);
            }
        }
        dir.verify_scope(self.boundary)?;
        Ok(dirs)
    }
}
