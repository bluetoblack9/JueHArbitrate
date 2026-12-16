use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use arbitrate_state::{atomic::write_atomic, session::Store};
use arbitrate_surfaces::sessionexport;
use arbitrate_tools::permission::FileIdentity;

use super::super::args::{FlagKind, flags_first, parse_leaf};

const HELP: &str = "arbitrate session — session-level utilities

Usage:
  arbitrate session export [id] [-o <file>]   Render a session transcript as markdown

Commands:
  export   Transcript JSONL → human-readable markdown: role sections, tool
           calls folded to summary lines, session timestamps. <id> defaults
           to the most-recently-updated session (see arbitrate -list); prints
           to stdout, or writes a file with -o.

Flags:
  -o <file>   Write the markdown to this file instead of stdout
";

const EXPORT_USAGE: &str =
    "Usage of session export:\n  -o string\n      write markdown to this file instead of stdout\n";

pub fn run(args: &[String]) -> Result<(), String> {
    let Some((verb, args)) = args.split_first() else {
        print!("{HELP}");
        return Ok(());
    };
    match verb.as_str() {
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(())
        }
        "export" => export(args),
        _ => Err(format!(
            "unknown session subcommand {verb:?} (try `arbitrate session help`)"
        )),
    }
}

fn export(args: &[String]) -> Result<(), String> {
    let ordered = flags_first(args, &["o"]);
    let flags = parse_leaf(&ordered, &[("o", FlagKind::String)], EXPORT_USAGE)?;
    if flags.positional.len() > 1 {
        return Err("usage: arbitrate session export [id] [-o <file>]".into());
    }
    let store = Store::resolve().map_err(|error| format!("session store: {error}"))?;
    let id = flags.positional.first().map(String::as_str).unwrap_or("");
    let outcome = if id.is_empty() {
        store
            .latest()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| {
                format!(
                    "no sessions in {} — pass an id (see `arbitrate -list`)",
                    store.dir().display()
                )
            })?
    } else {
        store
            .load(id)
            .map_err(|error| format!("export: {error} (see `arbitrate -list`)"))?
    };

    let session = outcome.session;
    let markdown = sessionexport::render(&session);
    let output = flags.string("o").unwrap_or("");
    if output.is_empty() {
        return io::stdout()
            .lock()
            .write_all(markdown.as_bytes())
            .map_err(|error| format!("export: write stdout: {error}"));
    }
    let source = store.dir().join(format!("{}.jsonl", session.id));
    write_markdown(&source, Path::new(output), markdown.as_bytes())?;
    eprintln!(
        "exported session {} → {output} ({} bytes)",
        session.id,
        markdown.len()
    );
    Ok(())
}

fn write_markdown(source: &Path, target: &Path, data: &[u8]) -> Result<(), String> {
    let write_error = |error| format!("export: write {}: {error}", target.display());
    let name = target
        .file_name()
        .ok_or_else(|| format!("export: invalid output path {}", target.display()))?;
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let identity =
        FileIdentity::from_file(&File::open(source).map_err(write_error)?).map_err(write_error)?;
    let reject_source = |path: &Path| {
        match fs::metadata(path) {
            Ok(metadata) if !metadata.is_file() => {
                return Err(format!(
                    "export: output {} is not a regular file",
                    target.display()
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(write_error(error)),
        }
        let other = FileIdentity::from_file(&File::open(path).map_err(write_error)?)
            .map_err(write_error)?;
        if (other.dev, other.ino) == (identity.dev, identity.ino) {
            return Err(format!(
                "export: output {} is the source session file",
                target.display()
            ));
        }
        Ok(())
    };
    let parent = resolve_output_parent(parent).map_err(write_error)?;
    reject_source(&parent.join(name))?;
    fs::create_dir_all(&parent)
        .map_err(|error| format!("export: mkdir {}: {error}", parent.display()))?;
    let physical = fs::canonicalize(&parent).map_err(write_error)?.join(name);
    reject_source(&physical)?;
    write_atomic(&physical, data, 0o644).map_err(write_error)
}

fn resolve_output_parent(parent: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(parent) {
        Ok(physical) => return Ok(physical),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    // Resolve ancestors before creating them. In particular, a missing
    // component followed by ".." can still lead back to the source file.
    let mut resolved = PathBuf::new();
    for component in std::path::absolute(parent)?.components() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                resolved.push(name);
                match fs::canonicalize(&resolved) {
                    Ok(physical) => resolved = physical,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            _ => resolved.push(component.as_os_str()),
        }
    }
    Ok(resolved)
}
