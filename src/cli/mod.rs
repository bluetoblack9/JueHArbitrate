//! CLI entry points.

pub mod args;
mod catalog;
pub mod fetchers;
mod help;
pub mod install;
mod json_out;
pub mod provider;
pub mod resume;
mod setup;

use arbitrate_state::{atomic::format_rfc3339_utc, session::Store};
use args::{FlagError, Flags};

pub fn run_process() -> i32 {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    match dispatch(&args) {
        Dispatch::Exit(code) => code,
        route => match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(async {
                match route {
                    Dispatch::Exit(code) => code,
                    Dispatch::Subcommand { verb, args } => subcommands::run(verb, args).await,
                    Dispatch::Headless(flags) => headless::run(*flags).await,
                }
            }),
            Err(error) => fail(format_args!("could not start async runtime: {error}")),
        },
    }
}

enum Dispatch<'args> {
    Exit(i32),
    Subcommand {
        verb: &'args str,
        args: &'args [String],
    },
    Headless(Box<Flags>),
}

fn dispatch(args: &[String]) -> Dispatch<'_> {
    let first = args.first().map_or("", String::as_str);
    match first {
        "skill" | "memory" | "session" | "checkpoint" | "undo" | "redo" | "hooks" => {
            return Dispatch::Subcommand {
                verb: first,
                args: &args[1..],
            };
        }
        "worktree" | "cron" | "agents" | "keys" | "serve" => return Dispatch::Exit(stub(first)),
        _ => {}
    }
    if help::help_requested(args) {
        print!("{}", help::usage());
        return Dispatch::Exit(0);
    }
    let flags = match Flags::parse(args) {
        Ok(flags) => flags,
        Err(error) => {
            let code = match error {
                FlagError::Help => 0,
                FlagError::Invalid(error) => {
                    eprintln!("{error}");
                    2
                }
            };
            eprint!("{}", help::usage());
            return Dispatch::Exit(code);
        }
    };
    let code = if flags.yolo && flags.plan {
        fail("--yolo and --plan are mutually exclusive")
    } else if flags.version {
        println!("{}", help::VERSION);
        0
    } else if flags.upgrade || flags.upgrade_force || flags.upgrade_dry_run {
        stub("-upgrade")
    } else if flags.upgrade_check {
        stub("-upgrade-check")
    } else if flags.install {
        match install::run_install() {
            Ok(message) => {
                println!("{message}");
                0
            }
            Err(error) => fail(error),
        }
    } else if !matches!(
        flags.theme.to_ascii_lowercase().as_str(),
        "auto" | "dark" | "light"
    ) {
        fail(format_args!(
            "--theme must be auto, dark, or light (got {:?})",
            flags.theme
        ))
    } else if flags.list {
        match print_session_list() {
            Ok(()) => 0,
            Err(error) => fail(error),
        }
    } else if matches!(first, "acp" | "goal" | "autopilot") {
        stub(first)
    } else if flags.rpc {
        stub("-rpc")
    } else if !flags.benchmark.is_empty() {
        stub("-benchmark")
    } else if flags.dream {
        stub("-dream")
    } else {
        return Dispatch::Headless(Box::new(flags));
    };
    Dispatch::Exit(code)
}

pub(super) fn uses_headless(flags: &Flags, stdin_is_terminal: bool) -> bool {
    flags.json || !flags.prompt.is_empty() || !stdin_is_terminal
}

fn fail(error: impl std::fmt::Display) -> i32 {
    eprintln!("arbitrate: {error}");
    1
}

fn stub(entry: &str) -> i32 {
    fail(format_args!("{entry}: not yet implemented"))
}

fn print_session_list() -> Result<(), arbitrate_state::session::SessionError> {
    let store = Store::resolve()?;
    let (sessions, errors) = store.list()?;
    for error in errors {
        eprintln!(
            "warning: skipped unreadable session: {}: {}",
            error.id, error.error
        );
    }
    if sessions.is_empty() {
        println!("no saved sessions in {}", store.dir().display());
        return Ok(());
    }
    println!(
        "{:<25}  {:<22}  {:<10}  {:>5}  {:>5}  PARENT",
        "ID", "UPDATED (UTC)", "MODEL", "TURNS", "TOOLS"
    );
    for session in sessions {
        let updated = format_rfc3339_utc(session.updated_at);
        let updated = updated.trim_end_matches('Z').replace('T', " ");
        let model = if session.model.len() > 10 {
            let mut cutoff = 10;
            while !session.model.is_char_boundary(cutoff) {
                cutoff -= 1;
            }
            format!("{}…", &session.model[..cutoff])
        } else {
            session.model
        };
        let parent = if session.parent_id.is_empty() {
            "-"
        } else {
            &session.parent_id
        };
        println!(
            "{:<25}  {updated:<22}  {model:<10}  {:>5}  {:>5}  {parent}",
            session.id, session.turns, session.tool_calls
        );
    }
    Ok(())
}

pub mod subcommands;

pub mod headless;
mod trust;
mod vision;
