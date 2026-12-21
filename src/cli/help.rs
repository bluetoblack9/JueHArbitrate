use super::args::{FlagKind, TOP_FLAG_HELP};

pub(super) const VERSION: &str = concat!("arbitrate ", env!("CARGO_PKG_VERSION"));

pub(super) fn help_requested(args: &[String]) -> bool {
    args.first().is_some_and(|arg| arg == "help")
        || args
            .iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
}

pub(super) fn usage() -> String {
    use std::fmt::Write;

    let mut usage = format!(
        "{VERSION} — terminal coding agent

Usage:
  arbitrate [flags]             interactive by default, print mode with -p, -json, or piped stdin
  arbitrate <command> [args]    run a command

Commands:
  skill        install, list, and manage skills and drafts
  memory       list, search, and manage project memory
  session      export a transcript to Markdown
  checkpoint   list, restore, and prune file checkpoints
  undo         undo file changes from a checkpoint
  redo         redo file changes from a checkpoint
  hooks        list, check, trust, and audit shell hooks
  worktree     manage Git worktrees (planned)
  cron         schedule prompts (planned)
  agents       manage typed-agent definitions (planned)
  keys         manage key bindings (planned)
  serve        run the remote control plane (planned)
  acp          run the Agent Client Protocol over stdio (planned)
  goal         run an unattended agent loop (planned)
  autopilot    orchestrate unattended agents (planned)

Flags:
"
    );
    let mut flags = TOP_FLAG_HELP.to_vec();
    flags.sort_unstable_by_key(|(name, _, _, _)| *name);
    for (name, kind, default, description) in flags {
        let argument = match kind {
            FlagKind::Bool => "",
            FlagKind::Int => " int",
            FlagKind::String => " string",
        };
        let _ = write!(usage, "  -{name}{argument}\n      {description}");
        if !default.is_empty() {
            match kind {
                FlagKind::String => {
                    let _ = write!(usage, " (default {default:?})");
                }
                _ => {
                    let _ = write!(usage, " (default {default})");
                }
            }
        }
        usage.push('\n');
    }
    usage
}
