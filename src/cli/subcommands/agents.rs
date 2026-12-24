use std::borrow::Cow;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use arbitrate_core::{
    agenttypes::{self, Definition, LoadStats, Set},
    config,
    paths::{Paths, canonical_project_root},
};
use arbitrate_state::agentsmgr::{self, CreateOptions, Scope};

use crate::cli::args::{FlagError, FlagKind, FlagParser};

const HELP: &str = "Usage: arbitrate agents <verb> [args]

Verbs:
  list (ls)                         List definitions with scope and routing.
  check                             Validate definition shapes and report load errors.
  create (new) <name> --description D  Create a user definition. Use --project for a shared definition.
  remove (rm) <name>                Remove a user definition. Use Git for project definitions.

Files:
  <project>/.arbitrate/agents/<name>.md   Project definitions, checked in.
  ~/.arbitrate/agents/<name>.md           User definitions.

Project definitions take precedence over user definitions, config overrides, and built-ins.
Tool names and route combinations are validated when a session loads the type and when it is used.";

const LIST_USAGE: &str = "Usage: arbitrate agents list";
const CHECK_USAGE: &str = "Usage: arbitrate agents check";
const CREATE_USAGE: &str = "Usage: arbitrate agents create <name> --description D [flags]

Writes <name>.md to ~/.arbitrate/agents/ or, with --project, to the current project's .arbitrate/agents/.

Flags:
  -body string          Role prompt. An empty body gets a TODO scaffold.
  -description string   One-line summary (required).
  -effort string        Saved effort hint: low, medium, or high.
  -max-turns int        Saved turn limit hint (0 omits it).
  -model string         Child model id.
  -project              Write to the checked-in project scope.
  -provider string      Child provider: deepseek, glm, or opencode.
  -tools string         Comma-separated tool names. An empty list inherits parent tools.
  -workflow string      Specify plan-analyze for analysis-only work.";
const REMOVE_USAGE: &str = "Usage: arbitrate agents remove <name>

Removes the user definition from ~/.arbitrate/agents/. Remove project definitions with Git.";

const CREATE_FLAGS: &[(&str, FlagKind)] = &[
    ("description", FlagKind::String),
    ("body", FlagKind::String),
    ("tools", FlagKind::String),
    ("provider", FlagKind::String),
    ("model", FlagKind::String),
    ("effort", FlagKind::String),
    ("workflow", FlagKind::String),
    ("max-turns", FlagKind::Int),
    ("project", FlagKind::Bool),
];

pub(super) fn run(
    args: &[String],
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), String> {
    let paths = Paths::resolve().ok();
    run_with(args, project_root, paths.as_ref(), out, err)
}

fn run_with(
    args: &[String],
    project: impl FnOnce() -> Result<PathBuf, String>,
    paths: Option<&Paths>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), String> {
    let (verb, rest) = args
        .split_first()
        .map_or(("help", &[][..]), |(verb, rest)| (verb.as_str(), rest));
    match verb {
        "help" | "-h" | "--help" => writeln!(out, "{HELP}").map_err(io_error),
        "list" | "ls" => inspect(rest, project, paths, out, err, false),
        "check" => inspect(rest, project, paths, out, err, true),
        "create" | "new" => create(rest, project, paths, out, err),
        "remove" | "rm" => remove(rest, project, paths, out, err),
        unknown => {
            let message = format!("unknown verb {unknown:?}");
            writeln!(err, "agents: {message}").map_err(io_error)?;
            usage_error(err, HELP, message)
        }
    }
}

fn inspect(
    args: &[String],
    project: impl FnOnce() -> Result<PathBuf, String>,
    paths: Option<&Paths>,
    out: &mut impl Write,
    err: &mut impl Write,
    check: bool,
) -> Result<(), String> {
    let (verb, usage) = if check {
        ("check", CHECK_USAGE)
    } else {
        ("list", LIST_USAGE)
    };
    let parsed = parse_flags(args, &[], err, usage)?;
    if let Some(arg) = parsed.positional.first() {
        return usage_error(err, usage, format!("{verb}: unexpected argument {arg:?}"));
    }
    let project = project()?;
    let (types, stats) = load_types(&project, paths);
    if check {
        print_check(out, stats)
    } else {
        print_list(out, err, &types, stats).map_err(io_error)
    }
}

fn print_check(out: &mut impl Write, stats: LoadStats) -> Result<(), String> {
    let mut counts = Vec::new();
    let mut custom = false;
    for (source, count) in stats.by_source {
        if count > 0 {
            custom |= source != "builtin";
            counts.push(format!("{source}: {count}"));
        }
    }
    writeln!(out, "{}", counts.join(", ")).map_err(io_error)?;
    for error in &stats.errors {
        writeln!(out, "error: {error}").map_err(io_error)?;
    }
    if !stats.errors.is_empty() {
        return Err(format!(
            "check: {} agent definition error(s)",
            stats.errors.len()
        ));
    }
    let message = if custom {
        "ok — all agent definitions valid"
    } else {
        "no agent definition files found — only the three built-ins will load"
    };
    writeln!(out, "{message}").map_err(io_error)
}

fn print_list(
    out: &mut impl Write,
    err: &mut impl Write,
    types: &Set,
    stats: LoadStats,
) -> io::Result<()> {
    writeln!(
        out,
        "{} agent type(s) defined (project > user > config > builtin on name collision)",
        types.len()
    )?;
    writeln!(
        out,
        "{:<18} {:<8} {:<22} DESCRIPTION",
        "TYPE", "ORIGIN", "LANE"
    )?;
    let definitions = types.list();
    for definition in &definitions {
        writeln!(
            out,
            "{:<18} {:<8} {:<22} {}",
            truncate(&definition.name, 18),
            truncate(definition.origin.as_str(), 8),
            truncate(&lane(definition), 22),
            truncate(&definition.description, 60),
        )?;
    }
    for definition in definitions {
        let shadowed = types.shadowed(&definition.name);
        if !shadowed.is_empty() {
            writeln!(
                out,
                "{} overrides: {}",
                definition.name,
                shadowed.join(", ")
            )?;
        }
    }
    for error in stats.errors {
        writeln!(err, "{error}")?;
    }
    Ok(())
}

fn lane(definition: &Definition) -> String {
    let mut label = match (definition.provider.as_str(), definition.model.as_str()) {
        ("", "") => "inherit".into(),
        (value, "") | ("", value) => value.to_owned(),
        (provider, model) => format!("{provider}/{model}"),
    };
    if !definition.effort.is_empty() {
        label.push_str(" effort=");
        label.push_str(&definition.effort);
    }
    if definition.max_turns > 0 {
        use std::fmt::Write as _;
        let _ = write!(label, " max_turns={}", definition.max_turns);
    }
    label
}

fn truncate(value: &str, threshold: usize) -> Cow<'_, str> {
    if value.len() <= threshold {
        return Cow::Borrowed(value);
    }
    let mut end = threshold - 1;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    Cow::Owned(format!("{}…", &value[..end]))
}

fn create(
    args: &[String],
    project: impl FnOnce() -> Result<PathBuf, String>,
    paths: Option<&Paths>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), String> {
    let Some((name, rest)) = args
        .split_first()
        .filter(|(name, _)| !name.starts_with('-'))
    else {
        return usage_error(
            err,
            CREATE_USAGE,
            "create: <name> must be the first argument (e.g. `arbitrate agents create my-type --description ...`)".into(),
        );
    };
    let flags = parse_flags(rest, CREATE_FLAGS, err, CREATE_USAGE)?;
    if !flags.positional.is_empty() {
        return usage_error(
            err,
            CREATE_USAGE,
            format!(
                "create: unexpected extra positional argument(s): [{}]",
                flags.positional.join(" ")
            ),
        );
    }
    let field = |name| flags.string(name).unwrap_or_default();
    let tools = field("tools")
        .split(',')
        .map(str::trim)
        .filter(|tool| !tool.is_empty())
        .collect::<Vec<_>>();
    let options = CreateOptions {
        name,
        description: field("description"),
        body: field("body"),
        tools: &tools,
        provider: field("provider"),
        model: field("model"),
        effort: field("effort"),
        workflow: field("workflow"),
        max_turns: flags.int("max-turns").unwrap_or_default(),
        scope: if flags.bool("project").unwrap_or_default() {
            Scope::Project
        } else {
            Scope::User
        },
    };
    let project = project()?;
    let file = agentsmgr::create(&project, paths, &options).map_err(|e| e.to_string())?;
    writeln!(out, "created {} -> {}", file.name, file.path.display()).map_err(io_error)?;
    writeln!(
        out,
        "takes effect on the next arbitrate launch (definitions load once at session start)"
    )
    .map_err(io_error)
}

fn remove(
    args: &[String],
    project: impl FnOnce() -> Result<PathBuf, String>,
    paths: Option<&Paths>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<(), String> {
    let flags = parse_flags(args, &[], err, REMOVE_USAGE)?;
    let [name] = flags.positional.as_slice() else {
        return usage_error(
            err,
            REMOVE_USAGE,
            "remove: exactly one <name> is required".into(),
        );
    };
    let project = project()?;
    let (types, _) = load_types(&project, paths);
    let file = agentsmgr::remove(&project, paths, &types, name).map_err(|e| e.to_string())?;
    writeln!(out, "removed {} ({})", file.name, file.path.display()).map_err(io_error)
}

fn load_types(project: &Path, paths: Option<&Paths>) -> (Set, LoadStats) {
    let cfg = paths.and_then(|paths| config::load_from(&paths.root().join(config::FILENAME)).ok());
    agenttypes::load_for_project(project, paths, cfg.as_ref())
}

fn project_root() -> Result<PathBuf, String> {
    let cwd = std::env::current_dir().map_err(|e| format!("getwd: {e}"))?;
    canonical_project_root(&cwd).map_err(|e| format!("getwd: {e}"))
}

fn parse_flags(
    args: &[String],
    specs: &[(&str, FlagKind)],
    err: &mut impl Write,
    usage: &str,
) -> Result<FlagParser, String> {
    match FlagParser::parse(args, specs) {
        Ok(flags) => Ok(flags),
        Err(FlagError::Help) => usage_error(err, usage, "flag: help requested".into()),
        Err(FlagError::Invalid(error)) => {
            writeln!(err, "{error}").map_err(io_error)?;
            usage_error(err, usage, error)
        }
    }
}

fn usage_error<T>(err: &mut impl Write, usage: &str, message: String) -> Result<T, String> {
    writeln!(err, "{usage}").map_err(io_error)?;
    Err(message)
}

fn io_error(error: io::Error) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_user_root_skips_user_layers_for_inspect_and_blocks_user_writes() {
        let root = std::env::temp_dir().join(format!(
            "arbitrate-agents-no-home-{:x}",
            u64::from_be_bytes(arbitrate_state::atomic::random_bytes_8().unwrap())
        ));
        std::fs::create_dir_all(&root).unwrap();
        let project = canonical_project_root(&root).unwrap();

        let call = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
            let mut out = Vec::new();
            let mut err = Vec::new();
            let res = run_with(&owned, || Ok(project.clone()), None, &mut out, &mut err);
            (
                res,
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            )
        };

        let (res, out, err) = call(&["check"]);
        assert!(res.is_ok(), "{res:?} {err}");
        assert!(err.is_empty());
        assert!(out.contains("builtin: 3"), "{out}");
        assert!(!out.contains("user ~/.arbitrate"), "{out}");
        assert!(!out.contains("config agents"), "{out}");

        let (res, out, err) = call(&["list"]);
        assert!(res.is_ok(), "{res:?} {err}");
        assert!(out.contains("general-purpose"), "{out}");

        let (res, out, _) = call(&[
            "create",
            "team-role",
            "--description",
            "project only",
            "--project",
        ]);
        assert!(res.is_ok(), "{res:?}");
        assert!(out.contains("created team-role -> "), "{out}");
        assert!(project.join(".arbitrate/agents/team-role.md").exists());

        let (res, _, _) = call(&["create", "user-role", "--description", "fails"]);
        let message = res.unwrap_err();
        assert!(message.contains("home dir unavailable"), "{message}");

        let (res, _, _) = call(&["remove", "team-role"]);
        let message = res.unwrap_err();
        assert!(message.contains("home dir unavailable"), "{message}");

        let _ = std::fs::remove_dir_all(&root);
    }
}
