use arbitrate_core::{keymap, paths::Paths};
use serde_json::json;
use std::{
    io::{self, Write},
    path::PathBuf,
};

use super::{
    super::args::{FlagError, FlagKind, FlagParser},
    SubcommandExit,
};

const HELP: &str = "arbitrate keys — inspect and validate the user-customisable TUI keymap

Usage:
  arbitrate keys <command> [flags]

Commands:
  list                List the active (action → key) keymap including
                      any ~/.arbitrate/keybindings.toml overrides.
  check [<path>]      Validate a keybindings.toml without launching the
                      TUI. Empty path → ~/.arbitrate/keybindings.toml.
                      Exit code 0 on success, 2 on errors.
  actions             List the closed set of rebindable actions and
                      their default keys. Use as the source of truth
                      when authoring keybindings.toml.

Flags (where applicable):
  --json              Emit JSON on stdout instead of human-readable text.
";

pub(super) fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> SubcommandExit {
    execute(args, out, err).unwrap_or_else(|e| SubcommandExit::Fail(format!("keys: {e}")))
}

fn default_path() -> io::Result<PathBuf> {
    Ok(Paths::resolve()
        .map_err(io::Error::other)?
        .user_keybindings())
}

fn execute(
    args: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> io::Result<SubcommandExit> {
    let Some((cmd, args)) = args.split_first() else {
        write!(err, "{HELP}")?;
        return Ok(SubcommandExit::Exit(2));
    };
    match cmd.as_str() {
        "help" | "-h" | "--help" => write!(out, "{HELP}")?,
        "list" | "actions" => {
            let json = match FlagParser::parse(args, &[("json", FlagKind::Bool)]) {
                Ok(flags) => flags.bool("json").unwrap_or_default(),
                Err(error) => {
                    if let FlagError::Invalid(message) = error {
                        writeln!(err, "{message}")?;
                    }
                    let format = if cmd == "list" { "JSONL" } else { "JSON array" };
                    writeln!(
                        err,
                        "Usage of keys {cmd}:\n  -json\n    \temit {format} on stdout"
                    )?;
                    return Ok(SubcommandExit::Exit(2));
                }
            };
            if cmd == "list" {
                list(out, json)?
            } else {
                actions(out, json)?
            }
        }
        "check" => {
            let path = match args.first() {
                Some(s) if !s.is_empty() && !s.starts_with('-') => PathBuf::from(s),
                _ => default_path()?,
            };
            let errors = keymap::check(&path);
            if !errors.is_empty() {
                for error in errors {
                    writeln!(err, "{error}")?;
                }
                return Ok(SubcommandExit::Exit(2));
            }
            writeln!(out, "ok: {}", path.display())?;
        }
        _ => {
            writeln!(err, "arbitrate keys: unknown subcommand {cmd:?}\n")?;
            write!(err, "{HELP}")?;
            return Ok(SubcommandExit::Exit(2));
        }
    }
    Ok(SubcommandExit::Ok)
}

fn list(out: &mut dyn Write, as_json: bool) -> io::Result<()> {
    let (map, _) = keymap::load(&default_path()?, &mut io::sink());
    if !as_json {
        writeln!(out, "Action                Key             Source")?;
        writeln!(out, "------                ---             ------")?;
    }
    for b in map.snapshot() {
        if as_json {
            serde_json::to_writer(
                &mut *out,
                &json!({"Action":b.action.as_str(),"Key":b.key,"Source":b.source,"Description":b.description}),
            )?;
            writeln!(out)?;
        } else {
            writeln!(out, "{:<22}{:<16}{}", b.action.as_str(), b.key, b.source)?;
        }
    }
    Ok(())
}

fn actions(out: &mut dyn Write, as_json: bool) -> io::Result<()> {
    let infos = keymap::all_actions();
    if as_json {
        let rows:Vec<_>=infos.iter().map(|a|json!({"Action":a.action.as_str(),"Default":a.default_key,"Description":a.description})).collect();
        serde_json::to_writer(&mut *out, &rows)?;
        return writeln!(out);
    }
    writeln!(out, "Action                Default         Description")?;
    writeln!(out, "------                -------         -----------")?;
    for info in infos {
        writeln!(
            out,
            "{:<22}{:<16}{}",
            info.action.as_str(),
            info.default_key,
            info.description
        )?;
    }
    writeln!(
        out,
        "\nEdit ~/.arbitrate/keybindings.toml with [bindings] section to override.\nExample:\n  [bindings]\n  clear-screen = \"ctrl+x\""
    )
}
