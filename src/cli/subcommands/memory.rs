use std::path::PathBuf;

use arbitrate_core::paths::{Paths, canonical_project_root};
use arbitrate_state::{
    atomic::{format_rfc3339_utc, unix_now_secs},
    memory::{Entry, ProjectMemory, half_life_from_env, score},
};

use super::super::args::{FlagKind, parse_leaf};

const HELP: &str = "Usage: arbitrate memory <verb> [args]

Verbs:
  list                List active entries with score (--all for stale, --archived for archived)
  show    <name>      Show full content of one entry
  search  <query>     Search entries by tagline or tags
  add                 Add a new entry (name, tagline, content, tags)
  archive <name>      Archive an entry (move to archived.jsonl)
  help                Show this help

";
const ARCHIVE_USAGE: &str = "usage: arbitrate memory archive <name> [-reason 'why']";
const ADD_USAGE: &str =
    "usage: arbitrate memory add <name> -tagline '...' -content '...' [-tags 'a,b,c']";

pub fn run(args: &[String]) -> Result<(), String> {
    let Some((verb, args)) = args.split_first() else {
        print!("{HELP}");
        return Ok(());
    };
    match verb.as_str() {
        "list" | "ls" => list(args),
        "show" | "get" => show(args),
        "search" | "find" => search(args),
        "archive" | "forget" => archive(args),
        "add" | "remember" => add(args),
        "help" | "-h" | "--help" => {
            print!("{HELP}");
            Ok(())
        }
        _ => {
            eprintln!("memory: unknown verb {verb:?}");
            print!("{HELP}");
            Err(format!("unknown verb {verb:?}"))
        }
    }
}

fn project_location() -> Result<(Paths, PathBuf), String> {
    let cwd = std::env::current_dir().map_err(|error| format!("getwd: {error}"))?;
    let cwd = canonical_project_root(&cwd).map_err(|error| error.to_string())?;
    let paths = Paths::resolve().map_err(|error| error.to_string())?;
    Ok((paths, cwd))
}

fn load() -> Result<Option<ProjectMemory>, String> {
    let (paths, cwd) = project_location()?;
    ProjectMemory::load_read_only(&paths, &cwd).map_err(|error| error.to_string())
}

fn ux_error(error: impl std::fmt::Display) -> Result<(), String> {
    eprintln!("memory: {error}");
    Ok(())
}

fn list(args: &[String]) -> Result<(), String> {
    let flags = parse_leaf(
        args,
        &[("all", FlagKind::Bool), ("archived", FlagKind::Bool)],
        "Usage of memory list:\n  -all\n      include stale entries\n  -archived\n      list archived entries instead of active ones\n",
    )?;
    let project = match load() {
        Ok(project) => project,
        Err(error) => return ux_error(error),
    };
    if flags.bool("archived").unwrap_or(false) {
        let archived = project
            .map(|project| project.load_archived())
            .transpose()
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        if archived.is_empty() {
            println!("no archived entries");
        }
        for e in archived {
            println!("  {:<30}  {}", e.name, e.tagline);
        }
        return Ok(());
    }
    let mut entries = project.map(|project| project.entries()).unwrap_or_default();
    if entries.is_empty() {
        println!("no memory entries");
        return Ok(());
    }
    let all = flags.bool("all").unwrap_or(false);
    entries.retain(|entry| all || entry.stale_since.is_none());
    if entries.is_empty() {
        println!("no active memory entries (use --all to include stale)");
        return Ok(());
    }
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    let now = unix_now_secs();
    let half_life = half_life_from_env();
    for entry in entries {
        let score = score(&entry, now, half_life);
        println!(
            "{:<30}  score={score:.2}{}\n  {}",
            entry.name,
            stale_label(&entry),
            entry.tagline
        );
    }
    Ok(())
}

fn show(args: &[String]) -> Result<(), String> {
    let flags = parse_leaf(args, &[], "Usage of memory show:\n")?;
    let name = flags.positional.first().map_or("", |value| value.trim());
    if name.is_empty() {
        eprintln!("usage: arbitrate memory show <name>");
        return Ok(());
    }
    let entry = match load() {
        Ok(project) => project.and_then(|project| project.get(name)),
        Err(error) => return ux_error(error),
    };
    let Some(entry) = entry else {
        return ux_error(format_args!("entry {name:?} not found"));
    };
    println!("Name:      {}\nTagline:   {}", entry.name, entry.tagline);
    if !entry.tags.is_empty() {
        println!("Tags:      {}", entry.tags.join(", "));
    }
    println!("Created:   {}", format_rfc3339_utc(entry.created_at));
    println!("Updated:   {}", format_rfc3339_utc(entry.updated_at));
    let recalled = if entry.last_recalled_at == 0 {
        "never".into()
    } else {
        format_rfc3339_utc(entry.last_recalled_at)
    };
    println!("Recalled:  {} times (last: {recalled})", entry.recall_count);
    if let Some(since) = entry.stale_since {
        println!("Stale:     true (since {})", format_rfc3339_utc(since));
    }
    if entry.pinned {
        println!("Pinned:    true");
    }
    if entry.auto_sourced {
        println!("Auto:      true");
    }
    println!("\n{}", entry.content);
    Ok(())
}

fn search(args: &[String]) -> Result<(), String> {
    let flags = parse_leaf(args, &[], "Usage of memory search:\n")?;
    let words = flags.positional.join(" ");
    let query = words.trim();
    if query.is_empty() {
        eprintln!("usage: arbitrate memory search <query>");
        return Ok(());
    }
    let query_lower = query.to_lowercase();
    let mut matches = match load() {
        Ok(project) => project.map(|project| project.entries()).unwrap_or_default(),
        Err(error) => return ux_error(error),
    };
    matches.retain(|entry| {
        entry.tagline.to_lowercase().contains(&query_lower)
            || entry
                .tags
                .iter()
                .any(|tag| tag.to_lowercase().contains(&query_lower))
    });
    if matches.is_empty() {
        println!("no entries matching {query:?}");
    }
    matches.sort_by(|left, right| left.name.cmp(&right.name));
    for entry in matches {
        println!(
            "{:<30}{}\n  {}",
            entry.name,
            stale_label(&entry),
            entry.tagline
        );
    }
    Ok(())
}

fn stale_label(entry: &Entry) -> &'static str {
    if entry.stale_since.is_some() {
        " [stale]"
    } else {
        ""
    }
}

fn archive(args: &[String]) -> Result<(), String> {
    let flags = parse_leaf(
        args,
        &[("reason", FlagKind::String)],
        "Usage of memory archive:\n  -reason string\n      archive reason (default \"manual archive\")\n",
    );
    let Ok(flags) = flags else {
        eprintln!("{ARCHIVE_USAGE}");
        return Ok(());
    };
    let name = flags.positional.first().map_or("", String::as_str);
    if name.is_empty() || name.starts_with('-') {
        eprintln!("{ARCHIVE_USAGE}");
        return Ok(());
    }
    let project = match load() {
        Ok(Some(project)) if project.get(name).is_some() => project,
        Ok(_) => return ux_error(format_args!("entry {name:?} not found")),
        Err(error) => return ux_error(error),
    };
    let reason = flags.string("reason").unwrap_or("manual archive");
    if let Err(error) = project.archive(name, Some(reason), unix_now_secs()) {
        return ux_error(format_args!("archive {name:?}: {error}"));
    }
    println!("archived {name:?} (reason: {reason})");
    Ok(())
}

fn add(args: &[String]) -> Result<(), String> {
    let Some((name, rest)) = args
        .split_first()
        .filter(|(name, _)| !name.starts_with('-'))
    else {
        eprintln!("{ADD_USAGE}");
        return Ok(());
    };
    let flags = parse_leaf(
        rest,
        &[
            ("tagline", FlagKind::String),
            ("content", FlagKind::String),
            ("tags", FlagKind::String),
        ],
        "Usage of memory add:\n  -content string\n      Full rationale (required)\n  -tagline string\n      One-line summary (required)\n  -tags string\n      Comma-separated tags (optional)\n",
    )?;
    let tagline = flags.string("tagline").unwrap_or("");
    let content = flags.string("content").unwrap_or("");
    if tagline.is_empty() || content.is_empty() {
        eprintln!("{ADD_USAGE}");
        return Ok(());
    }
    let (paths, cwd) = match project_location() {
        Ok(location) => location,
        Err(error) => return ux_error(error),
    };
    let now = unix_now_secs();
    let project = match ProjectMemory::load_or_create(&paths, &cwd, now) {
        Ok(project) => project,
        Err(error) => return ux_error(error),
    };
    let mut entry = Entry::new(name, tagline, content);
    entry.tags = flags
        .string("tags")
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_owned)
        .collect();
    if let Err(error) = project.add(entry, now) {
        return ux_error(format_args!("add {name:?}: {error}"));
    }
    println!("added {name:?} to project memory");
    Ok(())
}
