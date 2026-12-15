//! The skill package manager and its read-only reports.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arbitrate_core::paths::{Paths, ROOT_DIR_NAME};
use arbitrate_state::atomic::{format_rfc3339_utc, unix_now_secs};
use arbitrate_state::skill::{self, InstallRecord, Skill, SkillSet, SkillType};
use arbitrate_state::skillmgr::{self, DraftInfo, DraftStore, SourceType, StageOptions};
use arbitrate_state::skillstats::{self, SkillCallAgg, StatsEntry};
use serde::Serialize;
use serde_json::json;

use super::duration;
use crate::cli::args::{FlagError, FlagKind, FlagParser};
use crate::cli::fetchers::{GitSubprocessFetcher, HttpTarballFetcher};

const HELP: &str = "arbitrate skill — manage installed skill packages

Usage:
  arbitrate skill <command> [flags] [args]

Commands:
  install <source>       Install a skill from a local path, git URL, or HTTPS archive
  uninstall <name>       Remove an installed skill
  update <name>          Re-fetch an installed skill from its recorded source
  update --all           Re-fetch every managed skill
  list                   Show every loaded skill (source, type, call count, last used)
  status <name>          Show source path, install record, shadowing and stats
  stats                  Show top skills by call count (or use --idle for unused skills)
  create <name>          Scaffold a skill package (SKILL.md + references/ + README.md)
  drafts                 List drafts awaiting review
  drafts show <name>     Show the draft and its provenance
  drafts approve <name>  Install a reviewed draft and remove it from the inbox
  drafts reject <name>   Delete a draft (rm is an alias)

Run 'arbitrate skill <command> --help' for command-specific flags.";

const INSTALL: &str = "Usage: arbitrate skill install [flags] <source>

Sources: local path, HTTPS archive (.tar.gz / .tgz / .tar / .zip), or git URL
with an optional #branch or #tag.

Flags:
  --name NAME        Override the skill name
  --force            Replace an existing skill
  --project          Install into <cwd>/.arbitrate/skills/
  --subpath DIR      Package directory within a Git repository
  --sha256 HASH      Expected SHA-256 of the HTTPS archive
  --type TYPE        Force local, git or https (default: infer from source)";
const UNINSTALL: &str = "Usage: arbitrate skill uninstall [--keep-stats] <name>

Flags:
  --keep-stats       Retain usage stats (default true, currently accepted as a no-op)";
const UPDATE: &str = "Usage:
  arbitrate skill update <name>
  arbitrate skill update --all";
const LIST: &str = "Usage: arbitrate skill list [--source project|user|builtin|other] [--json]";
const STATUS: &str = "Usage: arbitrate skill status [--json] <name>";
const STATS: &str = "Usage: arbitrate skill stats [--top N] [--since DURATION] [--distill] [--idle DURATION] [--json]

Flags:
  --top N            Highest call counts to show (default 10, 0 is unlimited)
  --since DURATION   Count calls within this window (default 720h)
  --distill          Report the distillation funnel
  --idle DURATION    List loaded skills with zero calls in this window
  --json             Emit JSON";
const CREATE: &str =
    "Usage: arbitrate skill create <name> --description DESCRIPTION [--project] [--into DIR]

Scaffolds SKILL.md, references/, and README.md. --into overrides --project.
The target package must not exist.";
const DRAFTS: &str = "Usage: arbitrate skill drafts [--json]

Lists drafts in ~/.arbitrate/skills/.drafts/.

  arbitrate skill drafts show <name>
  arbitrate skill drafts approve [--project|--user] [--force] <name>
  arbitrate skill drafts reject <name>  (rm is an alias)";
const DRAFT_SHOW: &str = "Usage: arbitrate skill drafts show <name>

Prints the draft's provenance and full SKILL.md.";
const DRAFT_APPROVE: &str =
    "Usage: arbitrate skill drafts approve [--project|--user] [--force] <name>

Installs the draft and removes it from the inbox. Scope defaults to the sidecar suggestion.";
const DRAFT_REJECT: &str = "Usage: arbitrate skill drafts reject <name>

Deletes a draft from ~/.arbitrate/skills/.drafts/. rm is an alias.";

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let (verb, rest) = args
        .split_first()
        .map_or(("", &[][..]), |(verb, rest)| (verb.as_str(), rest));
    match verb {
        "" | "help" | "-h" | "--help" => {
            println!("{HELP}");
            Ok(())
        }
        "install" => install(rest),
        "uninstall" | "remove" | "rm" => uninstall(rest),
        "update" => update(rest),
        "list" | "ls" => list(rest),
        "status" => status(rest),
        "stats" => stats(rest),
        "create" | "new" => create(rest),
        "drafts" => drafts(rest),
        _ => Err(format!(
            "unknown skill subcommand {verb:?} (try `arbitrate skill help`)"
        )),
    }
}

fn parse(args: &[String], flags: &[(&str, FlagKind)], usage: &str) -> Result<FlagParser, String> {
    FlagParser::parse(args, flags).map_err(|error| {
        let message = match error {
            FlagError::Help => "flag: help requested".into(),
            FlagError::Invalid(message) => {
                eprintln!("{message}");
                message
            }
        };
        eprintln!("{usage}");
        message
    })
}

fn usage_error(usage: &str, message: impl Into<String>) -> String {
    eprintln!("{usage}");
    message.into()
}

fn require_one<'a>(flags: &'a FlagParser, usage: &str, error: &str) -> Result<&'a str, String> {
    match flags.positional.as_slice() {
        [value] => Ok(value),
        _ => Err(usage_error(usage, error)),
    }
}

fn nonempty_flag(flags: &FlagParser, name: &str) -> Option<String> {
    flags
        .string(name)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn cwd() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|error| format!("could not get working directory: {error}"))
}

fn install(args: &[String]) -> Result<(), String> {
    use FlagKind::{Bool, String};
    let flags = parse(
        args,
        &[
            ("type", String),
            ("name", String),
            ("subpath", String),
            ("sha256", String),
            ("force", Bool),
            ("project", Bool),
        ],
        INSTALL,
    )?;
    let source = require_one(&flags, INSTALL, "install: exactly one <source> is required")?;
    let source_type = flags.string("type").unwrap_or_default();
    let source_type = match source_type.to_ascii_lowercase().as_str() {
        "" => SourceType::Auto,
        "local" => SourceType::Local,
        "git" => SourceType::Git,
        "https" => SourceType::Https,
        _ => {
            return Err(format!(
                "--type must be local, git, or https (got {source_type:?})"
            ));
        }
    };
    let installed = skillmgr::install(&skillmgr::InstallOptions {
        stage: StageOptions {
            source: source.to_owned(),
            source_type,
            name: nonempty_flag(&flags, "name"),
            subpath: nonempty_flag(&flags, "subpath"),
            sha256: nonempty_flag(&flags, "sha256"),
            tarball_fetcher: Some(Arc::new(HttpTarballFetcher::default())),
            git_fetcher: Some(Arc::new(GitSubprocessFetcher)),
        },
        project: flags.bool("project").unwrap_or_default(),
        project_dir: None,
        user_dir: None,
        force: flags.bool("force").unwrap_or_default(),
        now: None,
        preserve_installed_at: None,
    })
    .map_err(|error| error.to_string())?;
    print_warnings(&installed.warnings);
    println!(
        "installed {} -> {}",
        installed.name,
        installed.dir.display()
    );
    Ok(())
}

fn uninstall(args: &[String]) -> Result<(), String> {
    let flags = parse(args, &[("keep-stats", FlagKind::Bool)], UNINSTALL)?;
    let name = require_one(
        &flags,
        UNINSTALL,
        "uninstall: exactly one <name> is required",
    )?;
    let removed = skillmgr::uninstall(&skillmgr::UninstallOptions {
        name: name.to_owned(),
        user_dir: None,
        builtins: None,
    })
    .map_err(|error| error.to_string())?;
    println!(
        "uninstalled {} (removed {})",
        removed.name,
        removed.path.display()
    );
    Ok(())
}

fn update(args: &[String]) -> Result<(), String> {
    let flags = parse(args, &[("all", FlagKind::Bool)], UPDATE)?;
    if flags.bool("all") == Some(true) {
        if !flags.positional.is_empty() {
            return Err("update: --all conflicts with a positional <name>".into());
        }
        let results = skillmgr::update_all(&skillmgr::UpdateAllOptions {
            user_dir: None,
            tarball_fetcher: Some(Arc::new(HttpTarballFetcher::default())),
            git_fetcher: Some(Arc::new(GitSubprocessFetcher)),
            now: None,
        })
        .map_err(|error| error.to_string())?;
        if results.is_empty() {
            println!("no managed skills to update");
        }
        let mut failures = 0;
        for result in &results {
            if let Some(error) = &result.error {
                eprintln!("  {}: {error}", result.name);
                failures += 1;
            } else if let Some(path) = &result.path {
                print_warnings(&result.warnings);
                println!("  {} -> {}", result.name, path.display());
            }
        }
        if failures > 0 {
            return Err(format!(
                "update --all: {failures} of {} skills failed",
                results.len()
            ));
        }
    } else {
        let name = require_one(
            &flags,
            UPDATE,
            "update: exactly one <name> is required (or use --all)",
        )?;
        let updated = skillmgr::update(&skillmgr::UpdateOptions {
            name: name.to_owned(),
            user_dir: None,
            tarball_fetcher: Some(Arc::new(HttpTarballFetcher::default())),
            git_fetcher: Some(Arc::new(GitSubprocessFetcher)),
            now: None,
        })
        .map_err(|error| error.to_string())?;
        if let Some(error) = updated.error {
            return Err(error.to_string());
        }
        let path = updated
            .path
            .ok_or_else(|| "update: missing installed path".to_owned())?;
        print_warnings(&updated.warnings);
        println!("updated {} -> {}", updated.name, path.display());
    }
    Ok(())
}

fn create(args: &[String]) -> Result<(), String> {
    let Some((name, rest)) = args
        .split_first()
        .filter(|(name, _)| !name.starts_with('-'))
    else {
        return Err(usage_error(
            CREATE,
            "create: <name> must be the first argument (e.g. `arbitrate skill create my-skill --description ...`)",
        ));
    };
    let flags = parse(
        rest,
        &[
            ("description", FlagKind::String),
            ("project", FlagKind::Bool),
            ("into", FlagKind::String),
        ],
        CREATE,
    )?;
    if !flags.positional.is_empty() {
        return Err(usage_error(
            CREATE,
            format!(
                "create: unexpected extra positional argument(s): {:?}",
                flags.positional
            ),
        ));
    }
    let description = nonempty_flag(&flags, "description").ok_or_else(|| {
        usage_error(
            CREATE,
            "create: --description is required (a skill without a description won't load)",
        )
    })?;
    let created = skillmgr::create(&skillmgr::CreateOptions {
        name: name.clone(),
        description,
        into: nonempty_flag(&flags, "into").map(PathBuf::from),
        project: flags.bool("project").unwrap_or_default(),
        ..Default::default()
    })
    .map_err(|error| error.to_string())?;
    println!("scaffolded {} -> {}", created.name, created.dir.display());
    println!(
        "next: edit SKILL.md to fill the TODO sections, then `arbitrate skill install` to test it elsewhere"
    );
    Ok(())
}

fn print_warnings(warnings: &[String]) {
    for warning in warnings {
        eprintln!("warning: {warning}");
    }
}

struct LoadedSkills {
    skills: SkillSet,
    user_skills_dir: Option<PathBuf>,
    project_skills_dir: PathBuf,
}

impl LoadedSkills {
    fn read() -> Result<Self, String> {
        let cwd = cwd()?;
        let user_skills_dir = Paths::resolve().ok().map(|paths| paths.user_skills());
        let project_skills_dir = cwd.join(ROOT_DIR_NAME).join("skills");
        let (skills, _) = skill::load(&skill::LoadOptions {
            project_dir: Some(cwd),
            user_skills_dir: user_skills_dir.clone(),
        });
        Ok(Self {
            skills,
            user_skills_dir,
            project_skills_dir,
        })
    }

    fn label(&self, skill: &Skill) -> &'static str {
        source_label(
            skill,
            self.user_skills_dir.as_deref(),
            &self.project_skills_dir,
        )
    }
}

fn source_label(
    skill: &Skill,
    user_skills_dir: Option<&Path>,
    project_skills_dir: &Path,
) -> &'static str {
    let source = Path::new(&skill.source);
    if skill.kind == SkillType::Builtin {
        "builtin"
    } else if user_skills_dir.is_some_and(|path| source.starts_with(path)) {
        "user"
    } else if source.starts_with(project_skills_dir) {
        "project"
    } else {
        "other"
    }
}

fn read_stats() -> Result<Vec<StatsEntry>, String> {
    let Ok(paths) = Paths::resolve() else {
        return Ok(Vec::new());
    };
    skillstats::read_stats(&paths.user_skill_stats())
        .map(|report| report.entries)
        .map_err(|error| error.to_string())
}

#[derive(Serialize)]
struct SkillRow<'a> {
    name: &'a str,
    source: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    calls: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    last_used: String,
    #[serde(skip_serializing_if = "str::is_empty")]
    top_model: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    top_provider: &'a str,
}

impl<'a> SkillRow<'a> {
    fn new(name: &'a str, source: &'a str, kind: &'a str, call: Option<&'a SkillCallAgg>) -> Self {
        Self {
            name,
            source,
            kind,
            calls: call.map_or(0, |call| call.count),
            last_used: call.map_or_else(String::new, |call| format_rfc3339_utc(call.last_used)),
            top_model: call.map_or("", |call| &call.top_model),
            top_provider: call.map_or("", |call| &call.top_provider),
        }
    }
}

fn list(args: &[String]) -> Result<(), String> {
    let flags = parse(
        args,
        &[("source", FlagKind::String), ("json", FlagKind::Bool)],
        LIST,
    )?;
    let loaded = LoadedSkills::read()?;
    let calls =
        skillstats::aggregate_calls(&read_stats().unwrap_or_default(), None, unix_now_secs());
    let filter = flags.string("source").unwrap_or_default();
    let mut rows: Vec<_> = loaded
        .skills
        .list()
        .into_iter()
        .filter_map(|skill| {
            let label = loaded.label(skill);
            (filter.is_empty() || filter == label).then(|| {
                SkillRow::new(
                    &skill.name,
                    label,
                    skill.kind.as_str(),
                    calls.get(&skill.name),
                )
            })
        })
        .collect();
    rows.sort_by_key(|row| row.name);
    if flags.bool("json") == Some(true) {
        return write_json(&rows);
    }
    if rows.is_empty() {
        println!("no skills loaded");
    } else {
        print_table(
            ["NAME", "SOURCE", "TYPE", "CALLS", "LAST_USED"],
            rows.iter().map(|row| {
                [
                    row.name.into(),
                    row.source.into(),
                    row.kind.into(),
                    row.calls.to_string(),
                    row.last_used.clone(),
                ]
            }),
        );
    }
    Ok(())
}

fn status(args: &[String]) -> Result<(), String> {
    let flags = parse(args, &[("json", FlagKind::Bool)], STATUS)?;
    let name = require_one(&flags, STATUS, "status: exactly one <name> is required")?;
    let loaded = LoadedSkills::read()?;
    let skill = loaded
        .skills
        .get(name)
        .ok_or_else(|| format!("status: skill {name:?} not loaded"))?;
    let calls =
        skillstats::aggregate_calls(&read_stats().unwrap_or_default(), None, unix_now_secs());
    let call = calls.get(name);
    let count = call.map_or(0, |call| call.count);
    let last_used = call.map(|call| format_rfc3339_utc(call.last_used));
    let source_tier = loaded.label(skill);
    let kind = skill.kind.as_str();
    let shadowed = loaded.skills.shadowed(name);
    let install = skill
        .install_source
        .as_ref()
        .map(install_source)
        .unwrap_or_default();
    let body_bytes = skill.body.len();

    if flags.bool("json") == Some(true) {
        let mut report = BTreeMap::from([
            ("name", json!(name)),
            ("type", json!(kind)),
            ("source", json!(skill.source)),
            ("source_tier", json!(source_tier)),
            ("body_bytes", json!(body_bytes)),
            ("calls", json!(count)),
        ]);
        for (key, value) in [
            ("version", &skill.version),
            ("license", &skill.license),
            ("author", &skill.author),
        ] {
            if !value.is_empty() {
                report.insert(key, json!(value));
            }
        }
        if let Some(last_used) = last_used {
            report.insert("last_used", json!(last_used));
        }
        if !skill.allowed_tools.is_empty() {
            report.insert("allowed_tools", json!(skill.allowed_tools));
        }
        if !shadowed.is_empty() {
            report.insert("shadowed", json!(shadowed));
        }
        if !install.is_empty() {
            report.insert("install_source", json!(install));
        }
        if let Some(call) = call {
            for (label, hist) in [("models", &call.models), ("providers", &call.providers)] {
                if !hist.is_empty() {
                    report.insert(label, json!(hist));
                }
            }
        }
        return write_json(&report);
    }

    println!(
        "{name}\n  type          {kind}\n  source_tier   {source_tier}\n  source        {}",
        skill.source
    );
    for (label, value) in [
        ("version", &skill.version),
        ("license", &skill.license),
        ("author", &skill.author),
    ] {
        if !value.is_empty() {
            println!("  {label:<14}{value}");
        }
    }
    if !skill.allowed_tools.is_empty() {
        println!(
            "  allowed_tools {} (recorded only — not enforced in v2)",
            skill.allowed_tools.join(", ")
        );
    }
    println!("  body_bytes    {body_bytes}\n  calls         {count}");
    if let Some(last_used) = last_used {
        println!("  last_used     {last_used}");
    }
    if !shadowed.is_empty() {
        println!("  shadowed_by_priority:");
        for path in shadowed {
            println!("    - {path}");
        }
    }
    if !install.is_empty() {
        println!("  install_source:");
        for (key, value) in install {
            println!("    {key:<13} {value}");
        }
    }
    if let Some(call) = call {
        print_histogram("models", &call.models);
        print_histogram("providers", &call.providers);
    }
    Ok(())
}

fn install_source(record: &InstallRecord) -> BTreeMap<&'static str, String> {
    let (url, reference) = if record.source_type == "git" {
        record
            .source
            .rsplit_once('#')
            .unwrap_or((&record.source, ""))
    } else {
        (record.source.as_str(), "")
    };
    let mut fields: BTreeMap<_, _> = [
        ("type", record.source_type.as_str()),
        ("url", url),
        ("ref", reference),
        ("subpath", record.subpath.as_deref().unwrap_or_default()),
        ("sha256", record.sha256.as_deref().unwrap_or_default()),
    ]
    .into_iter()
    .filter(|(_, value)| !value.is_empty())
    .map(|(key, value)| (key, value.to_owned()))
    .collect();
    fields.insert("installed_at", format_rfc3339_utc(record.installed_at));
    fields
}

fn print_histogram(label: &str, histogram: &BTreeMap<String, u64>) {
    if !histogram.is_empty() {
        let mut rows: Vec<_> = histogram.iter().collect();
        rows.sort_by_key(|&(name, count)| (std::cmp::Reverse(count), name));
        println!("  {label}:");
        for (name, count) in rows {
            println!("    {name:<30} {count}");
        }
    }
}

fn stats(args: &[String]) -> Result<(), String> {
    use FlagKind::{Bool, Int, String};
    let flags = parse(
        args,
        &[
            ("top", Int),
            ("since", String),
            ("distill", Bool),
            ("idle", String),
            ("json", Bool),
        ],
        STATS,
    )?;
    let parse_duration = |name| {
        flags
            .string(name)
            .map(duration)
            .transpose()
            .map_err(|error| {
                eprintln!("{error}");
                usage_error(STATS, error)
            })
    };
    let since = parse_duration("since")?.unwrap_or(720 * 3600);
    let idle = parse_duration("idle")?;
    let distill = flags.bool("distill").unwrap_or_default();
    let as_json = flags.bool("json").unwrap_or_default();
    if let Some(idle) = idle {
        if distill || flags.explicit("top") || flags.explicit("since") {
            return Err("stats: --idle cannot be combined with --top, --since or --distill (the window comes from --idle itself)".into());
        }
        if idle <= 0 {
            return Err("stats: --idle requires a positive duration (e.g. --idle 720h)".into());
        }
    }

    let entries = read_stats()?;
    let now = unix_now_secs();
    if distill {
        return report_funnel(&entries, since, now, as_json);
    }
    if let Some(window) = idle {
        return report_idle(
            &entries,
            window,
            flags.string("idle").unwrap_or_default(),
            now,
            as_json,
        );
    }

    let calls = skillstats::aggregate_calls(&entries, Some(since), now);
    let mut rows: Vec<_> = calls
        .iter()
        .map(|(name, call)| SkillRow::new(name, "", "", Some(call)))
        .collect();
    rows.sort_by_key(|row| (std::cmp::Reverse(row.calls), row.name));
    if let Ok(top) = usize::try_from(flags.int("top").unwrap_or(10))
        && top > 0
    {
        rows.truncate(top);
    }
    if as_json {
        return write_json(&rows);
    }
    if rows.is_empty() {
        println!("no skill calls recorded in the selected window");
    } else {
        print_table(
            ["NAME", "CALLS", "LAST_USED", "TOP_MODEL", "TOP_PROVIDER"],
            rows.into_iter().map(|row| {
                [
                    row.name.into(),
                    row.calls.to_string(),
                    row.last_used,
                    row.top_model.into(),
                    row.top_provider.into(),
                ]
            }),
        );
    }
    Ok(())
}

fn report_funnel(
    entries: &[StatsEntry],
    since: i64,
    now: i64,
    as_json: bool,
) -> Result<(), String> {
    let funnel = skillstats::aggregate_funnel(entries, Some(since), now);
    if funnel.is_empty() {
        println!(
            "no distillation telemetry recorded (rows appear after the auto path runs; $SEEK_AUTO_SKILL_DISTILL=1)"
        );
    } else if as_json {
        return write_json(&funnel);
    } else {
        let order = skillstats::FUNNEL_STAGE_ORDER;
        let mut stages: Vec<_> = funnel.iter().collect();
        stages.sort_by_key(|&(stage, _)| {
            (
                order
                    .iter()
                    .position(|known| known == stage)
                    .unwrap_or(order.len()),
                stage,
            )
        });
        print_table(
            ["STAGE", "VERDICT", "COUNT"],
            stages.into_iter().flat_map(|(stage, verdicts)| {
                verdicts.iter().map(move |(verdict, count)| {
                    [stage.clone(), verdict.clone(), count.to_string()]
                })
            }),
        );
    }
    Ok(())
}

#[derive(Serialize)]
struct IdleRow {
    name: String,
    source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_used: Option<String>,
}

fn report_idle(
    entries: &[StatsEntry],
    window: i64,
    display_window: &str,
    now: i64,
    as_json: bool,
) -> Result<(), String> {
    let loaded = LoadedSkills::read()?;
    let rows: Vec<_> = skillstats::idle_skills(&loaded.skills, entries, window, now)
        .into_iter()
        .map(|row| IdleRow {
            source: loaded
                .skills
                .get(&row.name)
                .map_or("other", |skill| loaded.label(skill)),
            name: row.name,
            last_used: row.last_used.map(format_rfc3339_utc),
        })
        .collect();
    if as_json {
        return write_json(&rows);
    }
    if rows.is_empty() {
        println!("no idle skills — every loaded skill was called within {display_window}");
    } else {
        print_table(
            ["NAME", "LAST_USED", "SOURCE"],
            rows.into_iter().map(|row| {
                [
                    row.name,
                    row.last_used.unwrap_or_else(|| "never".into()),
                    row.source.into(),
                ]
            }),
        );
    }
    Ok(())
}

fn drafts(args: &[String]) -> Result<(), String> {
    let (verb, rest) = args
        .split_first()
        .map_or(("", &[][..]), |(verb, rest)| (verb.as_str(), rest));
    match verb {
        "show" => draft_show(rest),
        "approve" => draft_approve(rest),
        "reject" | "rm" => draft_reject(rest),
        _ => draft_list(args),
    }
}

fn draft_store() -> Result<DraftStore, String> {
    Paths::resolve()
        .map(|paths| DraftStore::new(paths.user_skills(), None))
        .map_err(|error| error.to_string())
}

fn draft_list(args: &[String]) -> Result<(), String> {
    let flags = parse(args, &[("json", FlagKind::Bool)], DRAFTS)?;
    let drafts = draft_store()?
        .list_drafts()
        .map_err(|error| error.to_string())?;
    if flags.bool("json") == Some(true) {
        let rows: Vec<_> = drafts.iter().map(draft_json).collect();
        return write_json(&rows);
    }
    if drafts.is_empty() {
        println!(
            "no skill drafts (drafts appear here after /distill extracts a reusable procedure)"
        );
    }
    for draft in drafts {
        let (date, sessions, funnel) = draft_provenance(&draft);
        let name = draft.name;
        println!(
            "{name}  [{}]  recurrence {}  scope {}  created {date}  from {sessions}  funnel {funnel}",
            draft.status, draft.recurrence, draft.suggested_scope
        );
        println!(
            "    show: arbitrate skill drafts show {name} · approve: arbitrate skill drafts approve {name} · reject: arbitrate skill drafts reject {name}"
        );
    }
    Ok(())
}

fn draft_json(draft: &DraftInfo) -> BTreeMap<&'static str, serde_json::Value> {
    let mut row = BTreeMap::from([
        ("name", json!(draft.name)),
        ("status", json!(draft.status)),
        ("recurrence", json!(draft.recurrence)),
        ("suggested_scope", json!(draft.suggested_scope)),
        ("dir", json!(draft.dir.to_string_lossy())),
    ]);
    if draft.created_at != 0 {
        row.insert("created_at", json!(format_rfc3339_utc(draft.created_at)));
    }
    if !draft.sources.is_empty() {
        let sources: Vec<_> = draft
            .sources
            .iter()
            .map(|source| {
                json!({
                    "session_id": source.session_id,
                    "project_id": source.project_id,
                    "at": format_rfc3339_utc(source.at),
                })
            })
            .collect();
        row.insert("sources", json!(sources));
    }
    if !draft.filter_trace.is_empty() {
        row.insert("filter_trace", json!(draft.filter_trace));
    }
    row
}

fn draft_provenance(draft: &DraftInfo) -> (String, String, String) {
    let date = if draft.created_at == 0 {
        "—".into()
    } else {
        format_rfc3339_utc(draft.created_at)
            .split('T')
            .next()
            .unwrap_or("—")
            .into()
    };
    let sessions = draft
        .sources
        .first()
        .filter(|source| !source.session_id.is_empty())
        .map_or_else(
            || "—".into(),
            |source| {
                let mut label = format!("session {}", source.session_id);
                if draft.sources.len() > 1 {
                    label.push_str(&format!(" (+{})", draft.sources.len() - 1));
                }
                label
            },
        );
    let funnel = if draft.filter_trace.is_empty() {
        "—".into()
    } else {
        draft
            .filter_trace
            .iter()
            .map(|entry| format!("{}:{}", entry.stage, entry.verdict))
            .collect::<Vec<_>>()
            .join(" ")
    };
    (date, sessions, funnel)
}

fn draft_show(args: &[String]) -> Result<(), String> {
    let flags = parse(args, &[], DRAFT_SHOW)?;
    let name = require_one(
        &flags,
        DRAFT_SHOW,
        "drafts show: exactly one <name> is required",
    )?;
    let detail = draft_store()?
        .read_draft(name)
        .map_err(|error| error.to_string())?;
    let (date, sessions, funnel) = draft_provenance(&detail.info);
    let draft = detail.info;
    println!(
        "{name}  [{}]  recurrence {}  suggested scope {}",
        draft.status, draft.recurrence, draft.suggested_scope
    );
    println!("  from {sessions}  created {date}  funnel {funnel}");
    println!("\n--- SKILL.md {}", "-".repeat(60));
    println!(
        "{}",
        String::from_utf8_lossy(&detail.md).trim_end_matches('\n')
    );
    println!("--- end SKILL.md {}", "-".repeat(55));
    skill::parse(&detail.md, "draft")
        .map_err(|error| format!("drafts show: draft SKILL.md no longer parses: {error}"))?;
    Ok(())
}

fn draft_approve(args: &[String]) -> Result<(), String> {
    let flags = parse(
        args,
        &[
            ("project", FlagKind::Bool),
            ("user", FlagKind::Bool),
            ("force", FlagKind::Bool),
        ],
        DRAFT_APPROVE,
    )?;
    let name = require_one(
        &flags,
        DRAFT_APPROVE,
        "drafts approve: exactly one <name> is required",
    )?;
    let project = flags.bool("project").unwrap_or_default();
    let user = flags.bool("user").unwrap_or_default();
    if project && user {
        return Err("drafts approve: --project and --user are mutually exclusive".into());
    }
    let store = draft_store()?;
    let detail = store.read_draft(name).map_err(|error| error.to_string())?;
    let (project, origin) = if project {
        (true, "--project")
    } else if user {
        (false, "--user")
    } else {
        (detail.info.suggested_scope != "user", "sidecar suggestion")
    };
    let source = detail
        .info
        .dir
        .into_os_string()
        .into_string()
        .map_err(|_| "drafts approve: draft path must be UTF-8".to_owned())?;
    let result = skillmgr::install(&skillmgr::InstallOptions {
        stage: StageOptions {
            source,
            source_type: SourceType::Local,
            name: None,
            subpath: None,
            sha256: None,
            tarball_fetcher: None,
            git_fetcher: None,
        },
        project,
        project_dir: None,
        user_dir: None,
        force: flags.bool("force").unwrap_or_default(),
        now: None,
        preserve_installed_at: None,
    })
    .map_err(|error| format!("drafts approve: {error} (draft kept in the inbox)"))?;
    print_warnings(&result.warnings);
    store.delete_draft(name).map_err(|error| {
        format!(
            "drafts approve: installed to {} but deleting the draft failed: {error}",
            result.dir.display()
        )
    })?;
    let scope = if project { "project" } else { "user" };
    println!(
        "approved {}: installed -> {} (scope: {scope}, {origin})",
        result.name,
        result.dir.display()
    );
    println!("restart the session for the manifest to pick it up");
    Ok(())
}

fn draft_reject(args: &[String]) -> Result<(), String> {
    let flags = parse(args, &[], DRAFT_REJECT)?;
    let name = require_one(
        &flags,
        DRAFT_REJECT,
        "drafts reject: exactly one <name> is required",
    )?;
    let path = draft_store()?
        .delete_draft(name)
        .map_err(|error| error.to_string())?;
    println!("rejected draft {name} (deleted {})", path.display());
    Ok(())
}

fn write_json(value: &impl Serialize) -> Result<(), String> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, value).map_err(|error| error.to_string())?;
    writeln!(stdout).map_err(|error| error.to_string())
}

fn print_table<const N: usize>(header: [&str; N], rows: impl Iterator<Item = [String; N]>) {
    let rows: Vec<_> = std::iter::once(header.map(str::to_owned))
        .chain(rows)
        .collect();
    let widths: [usize; N] = std::array::from_fn(|column| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or_default()
    });
    for row in rows {
        for (column, value) in row.iter().enumerate() {
            if column + 1 == N {
                println!("{value}");
            } else {
                print!("{value:<width$}  ", width = widths[column]);
            }
        }
    }
}
