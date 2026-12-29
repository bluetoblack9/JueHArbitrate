//! CLI entry points.

pub mod args;
mod catalog;
mod cron_host;
pub mod fetchers;
mod help;
pub mod install;
mod json_out;
pub mod pathprompt;
pub mod provider;
pub mod resume;
mod setup;
mod tui_distill;
mod tui_host;
mod tui_review;
pub mod tui_session;
mod unattended;
pub mod upgrade;

use arbitrate_state::{atomic::format_rfc3339_utc, session::Store};
use args::{FlagError, Flags};

pub fn run_process() -> i32 {
    run_process_with_host(headless::Host::default(), None)
}

/// Run the ordinary argv dispatcher with the embedding application's services.
pub fn run_process_with_host(
    mut host: headless::Host,
    options: Option<arbitrate_tools::routines::tick::TickOptions>,
) -> i32 {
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
                    Dispatch::Subcommand { verb, args } => {
                        subcommands::run_with_cron_options(verb, args, options).await
                    }
                    Dispatch::Headless(flags) => {
                        host.cron_options = options.or(host.cron_options);
                        headless::run_host(*flags, host).await
                    }
                    Dispatch::Upgrade(request) => upgrade::run(request).await,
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
    Upgrade(upgrade::Request),
}

enum Entry<'a> {
    Subcommand(&'a str),
    Stub(&'a str),
    Help,
    Flags(Result<Box<Flags>, FlagError>),
}

fn entry(args: &[String]) -> Entry<'_> {
    match args.first().map_or("", String::as_str) {
        verb @ ("skill" | "memory" | "session" | "checkpoint" | "undo" | "redo" | "hooks"
        | "worktree" | "agents" | "cron") => Entry::Subcommand(verb),
        verb @ ("keys" | "serve") => Entry::Stub(verb),
        _ if help::help_requested(args) => Entry::Help,
        _ => Entry::Flags(Flags::parse(args).map(Box::new)),
    }
}

enum Shortcut {
    Conflict,
    Version,
    Upgrade(upgrade::Request),
    Install,
}

fn shortcut(flags: &Flags) -> Option<Shortcut> {
    if flags.yolo && flags.plan {
        Some(Shortcut::Conflict)
    } else if flags.version {
        Some(Shortcut::Version)
    } else if let Some(request) = upgrade::Request::from_flags(flags) {
        Some(Shortcut::Upgrade(request))
    } else if flags.install {
        Some(Shortcut::Install)
    } else {
        None
    }
}

enum FlagRoute {
    InvalidTheme,
    List,
    Stub(&'static str),
    Run,
}

fn flag_route(flags: &Flags) -> FlagRoute {
    if !matches!(
        flags.theme.to_ascii_lowercase().as_str(),
        "auto" | "dark" | "light"
    ) {
        FlagRoute::InvalidTheme
    } else if flags.list {
        FlagRoute::List
    } else if flags.rpc {
        FlagRoute::Stub("-rpc")
    } else if !flags.benchmark.is_empty() {
        FlagRoute::Stub("-benchmark")
    } else if flags.dream {
        FlagRoute::Stub("-dream")
    } else {
        FlagRoute::Run
    }
}

fn positional_entry(args: &[String]) -> Option<&str> {
    args.first().map(String::as_str).filter(|arg| *arg == "acp")
}

/// Reports whether the invocation will enter the interactive TUI.
pub fn is_interactive_invocation(args: &[String], stdin_is_terminal: bool) -> bool {
    match entry(args) {
        Entry::Flags(Ok(flags)) if positional_entry(args).is_none() => {
            pathprompt::will_use_tui(&flags, stdin_is_terminal)
        }
        _ => false,
    }
}

fn dispatch(args: &[String]) -> Dispatch<'_> {
    let flags = match entry(args) {
        Entry::Subcommand(verb) => {
            return Dispatch::Subcommand {
                verb,
                args: &args[1..],
            };
        }
        Entry::Stub(verb) => return Dispatch::Exit(stub(verb)),
        Entry::Help => {
            print!("{}", help::usage());
            return Dispatch::Exit(0);
        }
        Entry::Flags(Ok(flags)) => flags,
        Entry::Flags(Err(error)) => {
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
    if let Some(shortcut) = shortcut(&flags) {
        let code = match shortcut {
            Shortcut::Conflict => fail("--yolo and --plan are mutually exclusive"),
            Shortcut::Version => {
                println!("{}", help::VERSION);
                0
            }
            Shortcut::Upgrade(request) => return Dispatch::Upgrade(request),
            Shortcut::Install => match install::run_install() {
                Ok(message) => {
                    println!("{message}");
                    0
                }
                Err(error) => fail(error),
            },
        };
        return Dispatch::Exit(code);
    }
    crate::upgrade::cleanup_stale_old();
    let code = match flag_route(&flags) {
        FlagRoute::InvalidTheme => fail(format_args!(
            "--theme must be auto, dark, or light (got {:?})",
            flags.theme
        )),
        FlagRoute::List => match print_session_list() {
            Ok(()) => 0,
            Err(error) => fail(error),
        },
        route @ (FlagRoute::Stub(_) | FlagRoute::Run) => {
            if let Some(verb) = positional_entry(args) {
                stub(verb)
            } else if unattended::Command::from_flags(&flags).is_some() {
                return Dispatch::Headless(flags);
            } else if let FlagRoute::Stub(verb) = route {
                stub(verb)
            } else {
                return Dispatch::Headless(flags);
            }
        }
    };
    Dispatch::Exit(code)
}

pub(super) fn uses_headless(flags: &Flags, stdin_is_terminal: bool) -> bool {
    unattended::Command::from_flags(flags).is_some()
        || flags.json
        || !flags.prompt.is_empty()
        || !stdin_is_terminal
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
