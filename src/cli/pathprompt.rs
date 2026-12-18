//! One-time Windows PATH prompt for interactive sessions.

use super::{FlagRoute, args::Flags, flag_route, shortcut, uses_headless};
use arbitrate_core::{
    config::{self, ConfigError},
    pathop::{self, PathopError, WindowsBackend},
};
use std::{
    borrow::Cow,
    io::{BufRead, Write},
    path::Path,
};

/// Classifies a parsed top-level flag invocation using the dispatcher rules.
pub fn will_use_tui(flags: &Flags, stdin_is_terminal: bool) -> bool {
    shortcut(flags).is_none()
        && matches!(flag_route(flags), FlagRoute::Run)
        && !uses_headless(flags, stdin_is_terminal)
}

/// Environment inputs for the shared prompt flow.
#[derive(Clone, Copy)]
pub struct Options<'a> {
    pub is_windows: bool,
    pub interactive: bool,
    pub stdin_is_terminal: bool,
    pub no_save: bool,
    pub config_path: &'a Path,
    pub executable_dir: Option<&'a str>,
}

impl Options<'_> {
    fn enabled(self) -> bool {
        self.is_windows && self.interactive && self.stdin_is_terminal && !self.no_save
    }
}

/// Run the prompt against a supplied Windows PATH backend and streams.
pub fn run_with(
    options: Options<'_>,
    input: &mut dyn BufRead,
    stderr: &mut dyn Write,
    cancelled: impl Fn() -> bool,
    backend: &mut dyn WindowsBackend,
) -> Result<(), ConfigError> {
    run(
        options,
        || options.executable_dir.map(Cow::Borrowed),
        input,
        stderr,
        cancelled,
        &mut InjectedPath(backend),
    )
}

/// Run the startup prompt after setup has saved its configuration.
pub fn maybe_windows_path_prompt(
    flags: &Flags,
    stdin_is_terminal: bool,
    config_path: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<(), ConfigError> {
    let options = Options {
        is_windows: cfg!(windows),
        interactive: will_use_tui(flags, stdin_is_terminal),
        stdin_is_terminal,
        no_save: flags.no_save,
        config_path,
        executable_dir: None,
    };
    if !options.enabled() {
        return Ok(());
    }
    run(
        options,
        || {
            let exe = std::env::current_exe().ok()?;
            let dir = arbitrate_core::paths::canonical_project_root(exe.parent()?).ok()?;
            dir.into_os_string().into_string().ok().map(Cow::Owned)
        },
        &mut std::io::stdin().lock(),
        &mut std::io::stderr().lock(),
        cancelled,
        &mut NativePath,
    )
}

fn run<'a>(
    options: Options<'_>,
    executable_dir: impl FnOnce() -> Option<Cow<'a, str>>,
    input: &mut dyn BufRead,
    stderr: &mut dyn Write,
    cancelled: impl Fn() -> bool,
    backend: &mut dyn PromptPath,
) -> Result<(), ConfigError> {
    if !options.enabled() || cancelled() {
        return Ok(());
    }
    let Ok(mut cfg) = config::load_from(options.config_path) else {
        return Ok(());
    };
    if cfg.path_prompt_done {
        return Ok(());
    }
    let Some(dir) = executable_dir() else {
        return Ok(());
    };
    let in_user = match backend.in_user(&dir) {
        Ok(found) => found,
        Err(error) => {
            let _ = writeln!(stderr, "warning: could not read user PATH: {error}");
            return Ok(());
        }
    };
    if !in_user && !backend.in_process(&dir) {
        if write!(stderr, "arbitrate is not in your PATH. Add it so you can run arbitrate from any terminal? [Y/n]: ")
            .and_then(|()| stderr.flush())
            .is_err()
        {
            return Ok(());
        }

        let mut line = String::new();
        if input.read_line(&mut line).is_err() {
            return Ok(());
        }
        let mut tokens = line.split_whitespace();
        let (Some(answer), None) = (tokens.next(), tokens.next()) else {
            return Ok(());
        };
        if cancelled() {
            return Ok(());
        }
        if answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes") {
            let _ = match backend.add(&dir) {
                Ok(true) => writeln!(
                    stderr,
                    "Added arbitrate to PATH. Restart your terminal for the change to take effect."
                ),
                Ok(false) => writeln!(
                    stderr,
                    "arbitrate is already in your user PATH. Restart your terminal for the change to take effect."
                ),
                Err(error) => writeln!(stderr, "warning: could not add to PATH: {error}"),
            };
        }
    } else if cancelled() {
        return Ok(());
    }

    cfg.path_prompt_done = true;
    config::save_to(options.config_path, &cfg)
}

trait PromptPath {
    fn in_user(&self, dir: &str) -> Result<bool, PathopError>;
    fn in_process(&self, dir: &str) -> bool;
    fn add(&mut self, dir: &str) -> Result<bool, PathopError>;
}

struct InjectedPath<'a>(&'a mut dyn WindowsBackend);

impl PromptPath for InjectedPath<'_> {
    fn in_user(&self, dir: &str) -> Result<bool, PathopError> {
        pathop::is_in_user_path_windows(dir, self.0)
    }

    fn in_process(&self, dir: &str) -> bool {
        self.0
            .abs(dir)
            .ok()
            .zip(
                self.0
                    .process_path()
                    .and_then(|path| path.into_string().ok()),
            )
            .is_some_and(|(dir, path)| pathop::path_contains_dir_windows(&path, &dir))
    }

    fn add(&mut self, dir: &str) -> Result<bool, PathopError> {
        pathop::ensure_in_path_windows(dir, false, self.0)
    }
}

struct NativePath;

impl PromptPath for NativePath {
    fn in_user(&self, dir: &str) -> Result<bool, PathopError> {
        pathop::is_in_user_path(dir)
    }

    fn in_process(&self, dir: &str) -> bool {
        pathop::is_in_path(dir)
    }

    fn add(&mut self, dir: &str) -> Result<bool, PathopError> {
        pathop::ensure_in_path(dir)
    }
}
