use std::io::{self, Write};
use std::sync::Arc;

use arbitrate_core::paths::Paths;
use arbitrate_state::{
    atomic::civil_from_unix_secs,
    checkpoint::{
        CheckpointConfig, CheckpointManager, CheckpointSink, RedoOptions, RestoreOptions,
        UndoOptions,
    },
    session::Store,
};

use crate::cli::args::{FlagError, FlagKind, FlagParser};

const HELP: &str = "arbitrate checkpoint — inspect / restore / prune the safety-net layer

Usage:
  arbitrate checkpoint <command> [flags] [args]

Commands:
  list                   List git checkpoints for a session (default: most recent)
  restore <turn>         Restore the working tree to the named checkpoint
  prune --before <date>  Delete checkpoint refs older than a date (RFC3339 or YYYY-MM-DD)

Shared flags:
  --session <id>         Operate on a specific session (default: most-recently-updated)
  --json                 (list only) emit JSONL on stdout

See also:
  arbitrate undo / arbitrate redo  File-level undo/redo (per-write granularity)";

pub fn run(verb: &str, args: &[String]) -> Result<(), String> {
    if verb != "checkpoint" {
        return files(verb, args);
    }
    let Some((command, rest)) = args.split_first() else {
        println!("{HELP}");
        return Ok(());
    };
    match command.as_str() {
        "list" | "ls" => list(rest),
        "restore" => restore(rest),
        "prune" => prune(rest),
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            Ok(())
        }
        _ => Err(format!(
            "unknown checkpoint subcommand {command:?} (try `arbitrate checkpoint help`)"
        )),
    }
}

struct StderrSink;

impl CheckpointSink for StderrSink {
    fn warn(&self, message: &str) {
        eprintln!("{message}");
    }
}

fn manager(session_flag: Option<&str>) -> Result<CheckpointManager, String> {
    let store = Store::resolve().map_err(|error| error.to_string())?;
    let session = match session_flag.filter(|id| !id.is_empty()) {
        Some(id) => store.load(id).map(Some),
        None => store.latest(),
    }
    .map_err(|error| format!("resolve session: {error}"))?
    .ok_or("no session to operate on — pass --session <id> or run `arbitrate -list`")?
    .session;
    let cwd: std::path::PathBuf = if session.cwd.is_empty() {
        std::env::current_dir().map_err(|error| error.to_string())?
    } else {
        session.cwd.into()
    };
    let project = match arbitrate_core::paths::canonical_project_root(&cwd) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::path::absolute(&cwd).map_err(|err| err.to_string())?
        }
        Err(error) => return Err(error.to_string()),
    };
    let paths = Paths::resolve().map_err(|error| error.to_string())?;
    Ok(CheckpointManager::new(CheckpointConfig {
        root: paths.root().to_owned(),
        session_id: session.id,
        project_abs: project.clone(),
        cwd: project,
        keep_on_exit: true,
        sink: Some(Arc::new(StderrSink)),
        git: None,
        clock: None,
    }))
}

fn flags(
    command: &str,
    args: &[String],
    options: &[(&str, FlagKind, &str)],
) -> Result<FlagParser, String> {
    let specs: Vec<_> = options
        .iter()
        .map(|&(name, kind, _)| (name, kind))
        .collect();
    FlagParser::parse(args, &specs).map_err(|error| {
        let error = match error {
            FlagError::Help => "flag: help requested".to_owned(),
            FlagError::Invalid(error) => {
                eprintln!("{error}");
                error
            }
        };
        eprintln!("Usage of {command}:");
        for (name, _, detail) in options {
            eprintln!("  -{name}{detail}");
        }
        error
    })
}

fn list(args: &[String]) -> Result<(), String> {
    let flags = flags(
        "checkpoint list",
        args,
        &[
            ("json", FlagKind::Bool, "\n    \temit JSONL"),
            (
                "session",
                FlagKind::String,
                " string\n    \tsession id (default: most-recently-updated)",
            ),
        ],
    )?;
    let manager = manager(flags.string("session"))?;
    let id = manager.session_id();
    let mut rows = manager
        .list_git_checkpoints()
        .map_err(|error| error.to_string())?;
    if flags.bool("json") == Some(true) {
        let mut out = io::stdout().lock();
        for row in rows {
            serde_json::to_writer(&mut out, &row).map_err(|error| error.to_string())?;
            writeln!(out).map_err(|error| error.to_string())?;
        }
        return Ok(());
    }
    if rows.is_empty() {
        println!("no git checkpoints for session {id}");
        return Ok(());
    }
    rows.sort_by_key(|row| row.turn);
    println!("session {id}");
    println!("{:<5} {:<20} {:<12} LABEL", "TURN", "TIMESTAMP", "BRANCH");
    for row in rows {
        let (y, mo, d, h, mi, s) = civil_from_unix_secs(row.created_at);
        let timestamp = format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}");
        let branch = truncate(&row.branch, 12);
        let label = truncate(&row.label, 64);
        println!("{:<5} {timestamp:<20} {branch:<12} {label}", row.turn);
    }
    Ok(())
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    text.chars().take(width - 1).chain(['…']).collect()
}

fn restore(args: &[String]) -> Result<(), String> {
    let flags = flags(
        "checkpoint restore",
        args,
        &[
            (
                "dry-run",
                FlagKind::Bool,
                "\n    \tlist affected files without modifying the working tree",
            ),
            (
                "force",
                FlagKind::Bool,
                "\n    \toverwrite a dirty working tree",
            ),
            ("session", FlagKind::String, " string\n    \tsession id"),
        ],
    )?;
    let arg = flags
        .positional
        .first()
        .ok_or("usage: arbitrate checkpoint restore <turn|last>")?;
    let turn = match arg.as_str() {
        "last" | "latest" | "-1" => 0,
        number => number
            .parse::<i64>()
            .ok()
            .filter(|&n| n > 0)
            .map(|n| n as u64)
            .ok_or_else(|| format!("invalid turn {arg:?}: pass a positive integer or `last`"))?,
    };
    let result = manager(flags.string("session"))?
        .restore_git(RestoreOptions {
            turn,
            dry_run: flags.bool("dry-run").unwrap_or(false),
            force: flags.bool("force").unwrap_or(false),
        })
        .map_err(|error| error.to_string())?;
    if result.dry_run {
        println!(
            "would restore turn {} (commit {}); {} affected file(s):",
            result.checkpoint.turn,
            result.checkpoint.commit_sha,
            result.affected_files.len()
        );
        for path in result.affected_files {
            println!("   {path}");
        }
    } else {
        println!(
            "restored turn {}: {} file(s) reset; HEAD unchanged at {}",
            result.checkpoint.turn,
            result.affected_files.len(),
            result.checkpoint.head_before
        );
    }
    Ok(())
}

fn prune(args: &[String]) -> Result<(), String> {
    let flags = flags(
        "checkpoint prune",
        args,
        &[
            (
                "before",
                FlagKind::String,
                " string\n    \tdelete checkpoints older than this date",
            ),
            ("session", FlagKind::String, " string\n    \tsession id"),
        ],
    )?;
    let date = flags
        .string("before")
        .filter(|date| !date.is_empty())
        .ok_or("--before is required (RFC3339 or YYYY-MM-DD)")?;
    let (epoch, formatted) = before_date(date)
        .ok_or_else(|| format!("could not parse --before={date:?} (try YYYY-MM-DD or RFC3339)"))?;
    let count = manager(flags.string("session"))?
        .prune_git(epoch)
        .map_err(|error| error.to_string())?;
    println!("pruned {count} checkpoint(s) before {formatted}");
    Ok(())
}

fn files(verb: &str, args: &[String]) -> Result<(), String> {
    let flags = flags(
        verb,
        args,
        &[
            (
                "force",
                FlagKind::Bool,
                "\n    \tskip external-modification check",
            ),
            (
                "n",
                FlagKind::Int,
                if verb == "undo" {
                    " int\n    \tnumber of undo steps (default 1)"
                } else {
                    " int\n    \tnumber of redo steps (default 1)"
                },
            ),
            ("session", FlagKind::String, " string\n    \tsession id"),
        ],
    )?;
    let path = flags
        .positional
        .first()
        .map(|raw| resolve_target_path(raw))
        .transpose()?;
    let count = usize::try_from(flags.int("n").unwrap_or(1).max(1)).unwrap_or(usize::MAX);
    let force = flags.bool("force").unwrap_or(false);
    let manager = manager(flags.string("session"))?;
    let error = if verb == "undo" {
        let outcome = manager.undo(UndoOptions { path, count, force });
        for result in outcome.completed {
            println!("undone: {}", result.restored);
        }
        outcome.error
    } else {
        let outcome = manager.redo(RedoOptions { path, count, force });
        for result in outcome.completed {
            println!("redone: {}", result.restored);
        }
        outcome.error
    };
    error.map_or(Ok(()), |error| Err(error.to_string()))
}

fn resolve_target_path(raw: &str) -> Result<std::path::PathBuf, String> {
    let abs = std::path::absolute(raw).map_err(|error| error.to_string())?;
    if !raw.ends_with(['/', '\\'])
        && let (Some(parent), Some(name)) = (abs.parent(), abs.file_name())
        && let Ok(canonical_parent) = arbitrate_core::paths::canonical_project_root(parent)
    {
        return Ok(canonical_parent.join(name));
    }
    Ok(abs)
}

fn digits(text: &str) -> Option<i64> {
    if text.bytes().all(|byte| byte.is_ascii_digit()) {
        text.parse().ok()
    } else {
        None
    }
}

fn before_date(text: &str) -> Option<(i64, String)> {
    let date = text.get(..10)?;
    if date.get(4..5)? != "-" || date.get(7..8)? != "-" {
        return None;
    }
    let year = digits(date.get(..4)?)?;
    let month = digits(date.get(5..7)?)?;
    let day = digits(date.get(8..10)?)?;
    let leap = |y: i64| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let month_days = [
        31,
        28 + i64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let month_index = usize::try_from(month - 1).ok()?;
    if !(1..=*month_days.get(month_index)?).contains(&day) {
        return None;
    }
    // Count whole years and months preceding the date in the proleptic Gregorian calendar.
    let days_before_year = |year: i64| {
        let prior = year - 1;
        prior * 365 + prior.div_euclid(4) - prior.div_euclid(100) + prior.div_euclid(400)
    };
    let days = days_before_year(year) - days_before_year(1970)
        + month_days[..month_index].iter().sum::<i64>()
        + day
        - 1;
    let midnight = days * 86_400;
    let tail = text.get(10..)?;
    if tail.is_empty() {
        return Some((midnight, format!("{date}T00:00:00Z")));
    }
    if !tail.starts_with('T') || tail.get(3..4)? != ":" || tail.get(6..7)? != ":" {
        return None;
    }
    let hour = digits(tail.get(1..3)?)?;
    let minute = digits(tail.get(4..6)?)?;
    let second = digits(tail.get(7..9)?)?;
    if hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let mut zone = tail.get(9..)?;
    let mut subsecond = 0;
    if let Some(remainder) = zone.strip_prefix(['.', ',']) {
        let boundary = remainder.find(|c: char| !c.is_ascii_digit())?;
        if boundary == 0 {
            return None;
        }
        // Checkpoint timestamps have second resolution. A nonzero fractional
        // threshold also includes timestamps at the start of that second.
        subsecond = i64::from(remainder[..boundary].bytes().any(|digit| digit != b'0'));
        zone = &remainder[boundary..];
    }
    let offset = match zone.as_bytes() {
        b"Z" => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let h = digits(zone.get(1..3)?)?;
            let m = digits(zone.get(4..6)?)?;
            if h >= 24 || m >= 60 {
                return None;
            }
            (h * 3600 + m * 60) * if *sign == b'+' { 1 } else { -1 }
        }
        _ => return None,
    };
    let epoch = midnight + hour * 3600 + minute * 60 + second + subsecond - offset;
    let zone = if offset == 0 { "Z" } else { zone };
    Some((
        epoch,
        format!("{date}T{hour:02}:{minute:02}:{second:02}{zone}"),
    ))
}
