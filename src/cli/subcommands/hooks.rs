use std::io::Write;
use std::path::PathBuf;

use arbitrate_agent::{
    hooks::BashSyntaxChecker,
    hooksconfig::{
        AuditLog, AuditQuery, Config, Event, ProjectGate, Scope, TrustStore, sort_by_name,
    },
};
use arbitrate_core::paths::{Paths, canonical_project_root};
use arbitrate_state::atomic::{format_rfc3339_utc, unix_now_secs};

use super::super::args::{FlagKind, parse_leaf_to, parse_leaf_with_to};

const HELP: &str = "Usage: arbitrate hooks <verb> [args]

Verbs:
  list                            List merged user and project hooks with average durations.
  check --event E [--tool T]      Dry-run hook matching for an event and tool.
  trust [--reset=<path>]          List trusted projects or reset a project.
  audit [--since D] [--tool T]    Print recent audit entries. Use --denied to show only denials.
  help                            Show this help.

Files:
  ~/.arbitrate/hooks.toml             User hooks.
  <project>/.arbitrate/hooks.toml     Project hooks.
  ~/.arbitrate/trusted-projects.json  Trust store.
  ~/.arbitrate/hooks-audit.jsonl      Audit log.
";

const AUDIT_USAGE: &str = "Usage of hooks audit:
  -denied
      only entries that were denied
  -limit int
      max entries to show (0 = all)
  -since duration
      only entries newer than this duration (e.g. 24h)
  -tool string
      only entries for this tool name
";

pub async fn run(args: &[String]) -> Result<(), String> {
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    run_with_io(args, &mut out, &mut err).await
}

pub async fn run_with_io(
    args: &[String],
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> Result<(), String> {
    let Some((verb, rest)) = args.split_first() else {
        return write!(out, "{HELP}").map_err(|error| error.to_string());
    };
    match verb.as_str() {
        "list" | "ls" => list(rest, out, err).await,
        "check" => check(rest, out, err).await,
        _ => run_sync_with_io(args, out, err),
    }
}

pub(super) fn run_sync_with_io(
    args: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<(), String> {
    let Some((verb, args)) = args.split_first() else {
        return write!(out, "{HELP}").map_err(|error| error.to_string());
    };
    match verb.as_str() {
        "trust" => trust(args, out, err),
        "audit" => audit(args, out, err),
        "help" | "--help" | "-h" => write!(out, "{HELP}").map_err(|error| error.to_string()),
        _ => {
            let _ = writeln!(err, "hooks: unknown verb {verb:?}");
            write!(out, "{HELP}").map_err(|error| error.to_string())?;
            Err(format!("unknown verb {verb:?}"))
        }
    }
}

async fn load(paths: &Paths, err: &mut (dyn Write + Send)) -> Result<Config, String> {
    let cwd = cwd()?;
    let canonical = canonical_project_root(&cwd).map_err(|error| error.to_string())?;
    let loaded = ProjectGate::new(paths, &canonical, false)
        .load_hooks(None, &BashSyntaxChecker::default(), None)
        .await;
    for diagnostic in loaded.diagnostics {
        let _ = writeln!(err, "{diagnostic}");
    }
    Ok(loaded.config)
}

fn cwd() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|error| format!("getwd: {error}"))
}

fn ux_error(err: &mut dyn Write, error: impl std::fmt::Display) -> Result<(), String> {
    let _ = writeln!(err, "hooks: {error}");
    Ok(())
}

async fn list(
    args: &[String],
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> Result<(), String> {
    let flags = parse_leaf_to(
        args,
        &[("by-name", FlagKind::Bool)],
        "Usage of hooks list:\n  -by-name\n      sort by name instead of event group\n",
        err,
    )?;
    let paths = Paths::resolve().map_err(|error| error.to_string())?;
    let mut rows = load(&paths, err).await?.summaries();
    if rows.is_empty() {
        writeln!(out, "no hooks configured").map_err(|error| error.to_string())?;
        return Ok(());
    }
    let audit = AuditLog::with_clock(&paths, unix_now_secs);
    let averages = tokio::task::spawn_blocking(move || audit.average_duration(50))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    if flags.bool("by-name").unwrap_or(false) {
        sort_by_name(&mut rows);
    }
    writeln!(
        out,
        "{:<12}  {:<8}  {:<30}  {:<10}  {:<10}  COMMAND",
        "EVENT", "SOURCE", "NAME", "TOOL", "AVG_MS"
    )
    .map_err(|error| error.to_string())?;
    for row in rows {
        let average = averages
            .get(&row.name)
            .map(|value| format!("{value:.0}"))
            .unwrap_or_default();
        let command = if row.command.len() > 60 {
            let mut cutoff = 57;
            while !row.command.is_char_boundary(cutoff) {
                cutoff -= 1;
            }
            format!("{}...", &row.command[..cutoff])
        } else {
            row.command
        };
        let skipped = row
            .skip_reason
            .map(|reason| format!(" [SKIPPED: {reason}]"))
            .unwrap_or_default();
        writeln!(
            out,
            "{:<12}  {:<8}  {:<30}  {:<10}  {average:<10}  {command}{skipped}",
            row.event.as_str(),
            row.source.as_str(),
            row.name,
            row.tool
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

async fn check(
    args: &[String],
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> Result<(), String> {
    let flags = parse_leaf_to(
        args,
        &[("event", FlagKind::String), ("tool", FlagKind::String)],
        "Usage of hooks check:\n  -event string\n      event name\n  -tool string\n      tool name (required for pre_tool and post_tool)\n",
        err,
    )?;
    let event = flags.string("event").unwrap_or("");
    if event.is_empty() {
        let _ = writeln!(err, "usage: arbitrate hooks check --event <e> [--tool <t>]");
        return Ok(());
    }
    let paths = Paths::resolve().map_err(|error| error.to_string())?;
    let config = load(&paths, err).await?;
    let Some(kind) = Event::ALL
        .iter()
        .copied()
        .find(|kind| kind.as_str() == event)
    else {
        return ux_error(err, format_args!("unknown event {event:?}"));
    };
    let pool = config.hooks(kind);
    if pool.is_empty() {
        writeln!(out, "no hooks for event {event}").map_err(|error| error.to_string())?;
        return Ok(());
    }
    let tool = flags.string("tool").unwrap_or("");
    let mut matched = false;
    for hook in pool {
        if matches!(kind, Event::PreTool | Event::PostTool)
            && (tool.is_empty() || !hook.matches_tool(tool))
        {
            continue;
        }
        matched = true;
        let budget = if kind == Event::PrePromptInject {
            format!("  max_bytes={}", hook.max_bytes)
        } else {
            String::new()
        };
        let skipped = hook
            .skip_reason
            .as_ref()
            .map(|reason| format!(" [skipped: {reason}]"))
            .unwrap_or_default();
        writeln!(
            out,
            "  {:<30}  source={}  timeout={}ms{budget}{skipped}",
            hook.name,
            hook.source.as_str(),
            hook.timeout_ms
        )
        .map_err(|error| error.to_string())?;
    }
    if !matched {
        writeln!(out, "no hooks match event={event} tool={tool}")
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn trust(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
    let flags = parse_leaf_to(
        args,
        &[("reset", FlagKind::String)],
        "Usage of hooks trust:\n  -reset string\n      remove a project's hooks approval; use 'all' to clear all hooks and MCP approvals\n",
        err,
    )?;
    let paths = match Paths::resolve() {
        Ok(paths) => paths,
        Err(error) => return ux_error(err, error),
    };
    let store = TrustStore::new(&paths);
    if let Some(reset) = flags.string("reset") {
        if reset == "all" {
            return match store.reset_all() {
                Ok(_) => {
                    writeln!(out, "trust store cleared").map_err(|error| error.to_string())?;
                    Ok(())
                }
                Err(error) => ux_error(err, error),
            };
        }
        let project = if reset.is_empty() {
            match cwd() {
                Ok(project) => project,
                Err(error) => return ux_error(err, error),
            }
        } else {
            PathBuf::from(reset)
        };
        return match store.reset(Scope::Hooks, &project) {
            Ok(_) => {
                writeln!(out, "trust cleared for {}", project.display())
                    .map_err(|error| error.to_string())?;
                Ok(())
            }
            Err(error) => ux_error(err, error),
        };
    }
    let listing = store.list();
    if let Some(warning) = listing.warning {
        let _ = writeln!(err, "hooks: {warning}");
    }
    if listing.entries.is_empty() {
        writeln!(out, "no trusted projects").map_err(|error| error.to_string())?;
        return Ok(());
    }
    writeln!(
        out,
        "{:<60}  {:<8}  {:<12}  APPROVED_AT",
        "PROJECT", "SCOPE", "SHA256"
    )
    .map_err(|error| error.to_string())?;
    for record in listing.entries {
        let digest = record.sha256.get(..12).unwrap_or(&record.sha256);
        let approved_at = format_rfc3339_utc(record.approved_at);
        writeln!(
            out,
            "{:<60}  {:<8}  {digest:<12}  {approved_at}",
            record.project_path,
            record.scope.as_str()
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn audit(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
    let mut since = 0;
    let flags = parse_leaf_with_to(
        args,
        &[
            ("since", FlagKind::String),
            ("tool", FlagKind::String),
            ("denied", FlagKind::Bool),
            ("limit", FlagKind::Int),
        ],
        AUDIT_USAGE,
        err,
        |name, value| {
            if name == "since" {
                since = super::duration(value)?;
            }
            Ok(())
        },
    )?;
    let limit = flags.int("limit").unwrap_or_default().max(0);
    let query = AuditQuery {
        since: (since > 0).then(|| unix_now_secs().saturating_sub(since)),
        tool: flags.string("tool").filter(|tool| !tool.is_empty()),
        denied_only: flags.bool("denied").unwrap_or(false),
        limit: usize::try_from(limit).unwrap_or(usize::MAX),
    };
    let paths = match Paths::resolve() {
        Ok(paths) => paths,
        Err(error) => return ux_error(err, error),
    };
    let log = AuditLog::with_clock(&paths, unix_now_secs);
    let rows = match log.query(query) {
        Ok(rows) => rows,
        Err(error) => return ux_error(err, error),
    };
    if rows.is_empty() {
        return match log.read() {
            Ok(all) => {
                if all.is_empty() {
                    writeln!(out, "no audit entries").map_err(|error| error.to_string())?;
                } else {
                    writeln!(out, "no matching audit entries")
                        .map_err(|error| error.to_string())?;
                }
                Ok(())
            }
            Err(error) => ux_error(err, error),
        };
    }
    writeln!(
        out,
        "{:<20}  {:<12}  {:<20}  {:<10}  {:<6}  {:<8}  DENIED/REASON",
        "TS", "EVENT", "HOOK", "TOOL", "EXIT", "DURATION"
    )
    .map_err(|error| error.to_string())?;
    for row in rows {
        let entry = row.entry;
        let reason = match (entry.denied, entry.reason.is_empty()) {
            (true, true) => "DENIED".to_owned(),
            (true, false) => format!("DENIED · {}", entry.reason),
            (false, _) => entry.reason,
        };
        writeln!(
            out,
            "{:<20}  {:<12}  {:<20}  {:<10}  {:<6}  {:<8}  {reason}",
            format_rfc3339_utc(row.ts),
            entry.event.as_str(),
            entry.hook,
            entry.tool,
            entry.exit_code,
            entry.duration_ms
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}
