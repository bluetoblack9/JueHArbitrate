use std::{future::Future, io::Write, time::Duration};

use arbitrate_core::paths::Paths;
use arbitrate_tools::{cancel::CancelSource, worktree::Manager};

use crate::cli::args::{FlagError, FlagKind, FlagParser};

const HOUR_NS: i64 = 3_600_000_000_000;
const HELP: &str = "Manage arbitrate-owned Git worktrees.

Usage: arbitrate worktree <command>
  list (ls)   List managed worktrees in this project.
  gc          Prune discarded rescue refs and collect orphan worktrees.
  help        Show this help.";
const GC_USAGE: &str = "Usage of worktree gc:
  -older-than duration
      prune discarded refs older than this age (default 48h, 0 = all)
  -orphan-after duration
      collect orphan worktrees older than this age (default 168h, 0 = disable)";

pub(super) async fn run(
    args: &[String],
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), String> {
    let (verb, rest) = args
        .split_first()
        .map_or(("help", &[][..]), |(verb, rest)| (verb.as_str(), rest));
    let mut older_than = 48 * HOUR_NS;
    let mut orphan_after = 168 * HOUR_NS;
    let parsed = match verb {
        "help" | "-h" | "--help" => return writeln!(out, "{HELP}").map_err(|e| e.to_string()),
        "list" | "ls" => FlagParser::parse(rest, &[]),
        "gc" => FlagParser::parse_with(
            rest,
            &[
                ("older-than", FlagKind::String),
                ("orphan-after", FlagKind::String),
            ],
            |name, value| {
                let age = super::duration_nanos(value)?;
                match name {
                    "older-than" => older_than = age,
                    "orphan-after" => orphan_after = age,
                    _ => unreachable!(),
                }
                Ok(())
            },
        ),
        _ => {
            return Err(format!(
                "unknown worktree subcommand {verb:?} (try `arbitrate worktree help`)"
            ));
        }
    };
    if let Err(error) = parsed {
        let message = match error {
            FlagError::Help => "flag: help requested".to_owned(),
            FlagError::Invalid(message) => {
                writeln!(err, "{message}").map_err(|e| e.to_string())?;
                message
            }
        };
        let usage = if verb == "gc" {
            GC_USAGE
        } else {
            "Usage of worktree list:"
        };
        writeln!(err, "{usage}").map_err(|e| e.to_string())?;
        return Err(message);
    }

    let list = verb != "gc";
    let command = if list { "worktree list" } else { "worktree gc" };
    let seconds = if list { 10 } else { 30 };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let (_parent, parent) = CancelSource::new();
    let (cancel, signal) = parent.child();
    let manager = new_manager().map_err(|e| format!("{command}: {e}"))?;
    if list {
        let mut rows = until(deadline, &cancel, manager.list_from_disk(&signal))
            .await
            .map_err(|e| format!("{command}: {e}"))?;
        rows.sort_by(|a, b| b.id.cmp(&a.id));
        if rows.is_empty() {
            writeln!(out, "no arbitrate-managed worktrees in this project")
        } else {
            writeln!(out, "{:<22}  {:<30}  PATH", "WT-ID", "BRANCH").map_err(|e| e.to_string())?;
            for row in rows {
                writeln!(
                    out,
                    "{:<22}  {:<30}  {}",
                    row.id,
                    row.branch,
                    row.path.display()
                )
                .map_err(|e| e.to_string())?;
            }
            Ok(())
        }
        .map_err(|e| e.to_string())
    } else {
        let result = until(
            deadline,
            &cancel,
            manager.prune_discarded(older_than, &signal),
        )
        .await;
        write_warnings(&manager, err)?;
        let count = result.map_err(|e| format!("{command}: {e}"))?;
        match count {
            0 => writeln!(out, "no discarded refs to prune"),
            1 => writeln!(out, "pruned 1 discarded ref"),
            _ => writeln!(out, "pruned {count} discarded refs"),
        }
        .map_err(|e| e.to_string())?;
        if orphan_after <= 0 {
            return Ok(());
        }
        let result = until(
            deadline,
            &cancel,
            manager.prune_orphans(orphan_after, &signal),
        )
        .await;
        write_warnings(&manager, err)?;
        let count = result.map_err(|e| format!("{command}: orphan pass: {e}"))?;
        match count {
            0 => writeln!(out, "no orphan worktrees to collect"),
            1 => writeln!(out, "collected 1 orphan worktree"),
            _ => writeln!(out, "collected {count} orphan worktrees"),
        }
        .map_err(|e| e.to_string())
    }
}

fn new_manager() -> Result<Manager, String> {
    let cwd = std::env::current_dir().map_err(|e| format!("getwd: {e}"))?;
    Manager::new(&Paths::resolve().map_err(|e| e.to_string())?, &cwd)
}

fn write_warnings(manager: &Manager, err: &mut impl Write) -> Result<(), String> {
    for warning in manager.take_warnings() {
        writeln!(err, "{warning}").map_err(|e| e.to_string())?;
    }
    Ok(())
}

async fn until<T>(
    deadline: tokio::time::Instant,
    cancel: &CancelSource,
    operation: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    if tokio::time::Instant::now() >= deadline {
        cancel.cancel();
        return Err("timed out".into());
    }
    tokio::pin!(operation);
    tokio::select! {
        biased;
        () = tokio::time::sleep_until(deadline) => {
            cancel.cancel();
            let _ = operation.await;
            Err("timed out".into())
        }
        result = &mut operation => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timeout_drains_the_cancelled_operation() {
        let (source, signal) = CancelSource::new();
        let mut cancelled = false;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
        let result = until(deadline, &source, async {
            signal.cancelled().await;
            cancelled = true;
            Ok(())
        })
        .await;
        assert_eq!(result, Err("timed out".into()));
        assert!(cancelled);
    }
}
