use std::path::PathBuf;

use arbitrate_agent::{
    hooks::BashSyntaxChecker,
    hooksconfig::{
        AuditLog, AuditQuery, Config, Event, ProjectGate, Scope, TrustStore, sort_by_name,
    },
};
use arbitrate_core::paths::{Paths, canonical_project_root};
use arbitrate_state::atomic::{format_rfc3339_utc, unix_now_secs};

use super::super::args::{FlagKind, parse_leaf, parse_leaf_with};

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
    let Some((verb, args)) = args.split_first() else {
        print!("{HELP}");
        return Ok(());
    };
    match verb.as_str() {
        "list" | "ls" => list(args).await,
        "check" => check(args).await,
        "trust" => trust(args),
        "audit" => audit(args),
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(())
        }
        _ => {
            eprintln!("hooks: unknown verb {verb:?}");
            print!("{HELP}");
            Err(format!("unknown verb {verb:?}"))
        }
    }
}

async fn load(paths: &Paths) -> Result<Config, String> {
    let cwd = cwd()?;
    let canonical = canonical_project_root(&cwd).map_err(|error| error.to_string())?;
    let loaded = ProjectGate::new(paths, &canonical, false)
        .load_hooks(None, &BashSyntaxChecker::default(), None)
        .await;
    for diagnostic in loaded.diagnostics {
        eprintln!("{diagnostic}");
    }
    Ok(loaded.config)
}

fn cwd() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|error| format!("getwd: {error}"))
}

fn ux_error(error: impl std::fmt::Display) -> Result<(), String> {
    eprintln!("hooks: {error}");
    Ok(())
}

async fn list(args: &[String]) -> Result<(), String> {
    let flags = parse_leaf(
        args,
        &[("by-name", FlagKind::Bool)],
        "Usage of hooks list:\n  -by-name\n      sort by name instead of event group\n",
    )?;
    let paths = Paths::resolve().map_err(|error| error.to_string())?;
    let mut rows = load(&paths).await?.summaries();
    if rows.is_empty() {
        println!("no hooks configured");
        return Ok(());
    }
    let averages = AuditLog::with_clock(&paths, unix_now_secs)
        .average_duration(50)
        .unwrap_or_default();
    if flags.bool("by-name").unwrap_or(false) {
        sort_by_name(&mut rows);
    }
    println!(
        "{:<12}  {:<8}  {:<30}  {:<10}  {:<10}  COMMAND",
        "EVENT", "SOURCE", "NAME", "TOOL", "AVG_MS"
    );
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
        println!(
            "{:<12}  {:<8}  {:<30}  {:<10}  {average:<10}  {command}{skipped}",
            row.event.as_str(),
            row.source.as_str(),
            row.name,
            row.tool
        );
    }
    Ok(())
}

async fn check(args: &[String]) -> Result<(), String> {
    let flags = parse_leaf(
        args,
        &[("event", FlagKind::String), ("tool", FlagKind::String)],
        "Usage of hooks check:\n  -event string\n      event name\n  -tool string\n      tool name (required for pre_tool and post_tool)\n",
    )?;
    let event = flags.string("event").unwrap_or("");
    if event.is_empty() {
        eprintln!("usage: arbitrate hooks check --event <e> [--tool <t>]");
        return Ok(());
    }
    let paths = Paths::resolve().map_err(|error| error.to_string())?;
    let config = load(&paths).await?;
    let Some(kind) = Event::ALL
        .iter()
        .copied()
        .find(|kind| kind.as_str() == event)
    else {
        return ux_error(format_args!("unknown event {event:?}"));
    };
    let pool = config.hooks(kind);
    if pool.is_empty() {
        println!("no hooks for event {event}");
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
        println!(
            "  {:<30}  source={}  timeout={}ms{budget}{skipped}",
            hook.name,
            hook.source.as_str(),
            hook.timeout_ms
        );
    }
    if !matched {
        println!("no hooks match event={event} tool={tool}");
    }
    Ok(())
}

fn trust(args: &[String]) -> Result<(), String> {
    let flags = parse_leaf(
        args,
        &[("reset", FlagKind::String)],
        "Usage of hooks trust:\n  -reset string\n      remove a project's hooks approval; use 'all' to clear all hooks and MCP approvals\n",
    )?;
    let paths = match Paths::resolve() {
        Ok(paths) => paths,
        Err(error) => return ux_error(error),
    };
    let store = TrustStore::new(&paths);
    if let Some(reset) = flags.string("reset") {
        if reset == "all" {
            return match store.reset_all() {
                Ok(_) => {
                    println!("trust store cleared");
                    Ok(())
                }
                Err(error) => ux_error(error),
            };
        }
        let project = if reset.is_empty() {
            match cwd() {
                Ok(project) => project,
                Err(error) => return ux_error(error),
            }
        } else {
            PathBuf::from(reset)
        };
        return match store.reset(Scope::Hooks, &project) {
            Ok(_) => {
                println!("trust cleared for {}", project.display());
                Ok(())
            }
            Err(error) => ux_error(error),
        };
    }
    let listing = store.list();
    if let Some(warning) = listing.warning {
        eprintln!("hooks: {warning}");
    }
    if listing.entries.is_empty() {
        println!("no trusted projects");
        return Ok(());
    }
    println!(
        "{:<60}  {:<8}  {:<12}  APPROVED_AT",
        "PROJECT", "SCOPE", "SHA256"
    );
    for record in listing.entries {
        let digest = record.sha256.get(..12).unwrap_or(&record.sha256);
        let approved_at = format_rfc3339_utc(record.approved_at);
        println!(
            "{:<60}  {:<8}  {digest:<12}  {approved_at}",
            record.project_path,
            record.scope.as_str()
        );
    }
    Ok(())
}

fn audit(args: &[String]) -> Result<(), String> {
    let mut since = 0;
    let flags = parse_leaf_with(
        args,
        &[
            ("since", FlagKind::String),
            ("tool", FlagKind::String),
            ("denied", FlagKind::Bool),
            ("limit", FlagKind::Int),
        ],
        AUDIT_USAGE,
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
        Err(error) => return ux_error(error),
    };
    let log = AuditLog::with_clock(&paths, unix_now_secs);
    let rows = match log.query(query) {
        Ok(rows) => rows,
        Err(error) => return ux_error(error),
    };
    if rows.is_empty() {
        return match log.read() {
            Ok(all) => {
                if all.is_empty() {
                    println!("no audit entries");
                } else {
                    println!("no matching audit entries");
                }
                Ok(())
            }
            Err(error) => ux_error(error),
        };
    }
    println!(
        "{:<20}  {:<12}  {:<20}  {:<10}  {:<6}  {:<8}  DENIED/REASON",
        "TS", "EVENT", "HOOK", "TOOL", "EXIT", "DURATION"
    );
    for row in rows {
        let entry = row.entry;
        let reason = match (entry.denied, entry.reason.is_empty()) {
            (true, true) => "DENIED".to_owned(),
            (true, false) => format!("DENIED · {}", entry.reason),
            (false, _) => entry.reason,
        };
        println!(
            "{:<20}  {:<12}  {:<20}  {:<10}  {:<6}  {:<8}  {reason}",
            format_rfc3339_utc(row.ts),
            entry.event.as_str(),
            entry.hook,
            entry.tool,
            entry.exit_code,
            entry.duration_ms
        );
    }
    Ok(())
}
