use std::{fmt::Display, io::Write, time::Duration};

use arbitrate_core::{
    config::{self, ConfigError, PushWebhook},
    paths::Paths,
};
use arbitrate_state::atomic::{format_rfc3339_utc, unix_now_secs};
use arbitrate_tools::{
    cancel::CancelSignal,
    routines::{
        job::{Job, Status, validate_name, validate_notify},
        run::new_run_id,
        schedule::Schedule,
        store::{CreateOptions, Store},
        tick::{DetailedRunOutcome, TickOptions, run_one_detailed, tick},
        webhook,
    },
};
use serde::Serialize;

use crate::cli::{
    args::{FlagError, FlagKind, FlagParser},
    cron_host,
};

const HELP: &str = "arbitrate cron — schedule prompts to run unattended

Usage:
  arbitrate cron create [flags] <prompt...>
      Register a job. Flags:
        --name N         job name (default: auto-generated)
        --at SCHEDULE    @every <duration>, aliases or five fields (default: @daily)
        --cwd DIR        working directory for the run (default: home directory)
        --max-runs N     delete after N runs (0 = unlimited)
        --no-yolo        disable yolo for plain prompt jobs (default: yolo on)
        --notify POLICY  always | on_failure | never (default: always)
        --force          overwrite an existing job with the same name
  arbitrate cron list [--json]   List registered jobs (alias: ls).
  arbitrate cron delete <name>   Remove a job (alias: rm).
  arbitrate cron run <name>      Run a job immediately.
  arbitrate cron tick            Run jobs due now and process external triggers.
  arbitrate cron config check [--probe]
      Validate push webhooks. --probe sends a test notification to each valid target.
  arbitrate cron help            Show this help.

Run arbitrate cron tick every minute from your OS scheduler. Set child environment
overrides in ~/.arbitrate/cron/env. See docs/guide-cron.md for platform setup.";

type FlagSpec = (&'static str, FlagKind, &'static str);

const CREATE: &[FlagSpec] = &[
    (
        "name",
        FlagKind::String,
        "job name (auto-generated if omitted)",
    ),
    (
        "at",
        FlagKind::String,
        "schedule expression (default @daily)",
    ),
    (
        "cwd",
        FlagKind::String,
        "working directory for the run (default: home directory)",
    ),
    (
        "max-runs",
        FlagKind::Int,
        "delete after N runs (0 = unlimited)",
    ),
    (
        "no-yolo",
        FlagKind::Bool,
        "disable yolo for plain prompt jobs",
    ),
    (
        "notify",
        FlagKind::String,
        "always | on_failure | never (default always)",
    ),
    (
        "force",
        FlagKind::Bool,
        "overwrite an existing job with the same name",
    ),
    (
        "autopilot",
        FlagKind::Bool,
        "run an unattended autopilot job",
    ),
    ("goal", FlagKind::Bool, "run an unattended goal job"),
];
const LIST: &[FlagSpec] = &[("json", FlagKind::Bool, "emit jobs as JSON")];
const RUN: &[FlagSpec] = &[(
    "timeout",
    FlagKind::String,
    "wall-clock cap for this run (default 30m)",
)];
const TICK: &[FlagSpec] = &[("verbose", FlagKind::Bool, "print idle and skipped messages")];
const CONFIG_CHECK: &[FlagSpec] = &[(
    "probe",
    FlagKind::Bool,
    "send a test notification to each webhook",
)];

pub(super) async fn run(
    args: &[String],
    out: &mut impl Write,
    err: &mut impl Write,
    override_options: Option<TickOptions>,
) -> Result<(), String> {
    let (verb, rest) = args
        .split_first()
        .map_or(("help", &[][..]), |(verb, rest)| (verb.as_str(), rest));
    let (command, specs, rest) = match verb {
        "help" | "-h" | "--help" => return writeln!(out, "{HELP}").map_err(message),
        "create" => ("create", CREATE, rest),
        "list" | "ls" => ("list", LIST, rest),
        "delete" | "rm" => ("delete", &[][..], rest),
        "run" => ("run", RUN, rest),
        "tick" => ("tick", TICK, rest),
        "config" => match rest.split_first() {
            Some((sub, args)) if sub == "check" => ("config check", CONFIG_CHECK, args),
            Some((sub, _)) if !sub.starts_with('-') => {
                return Err(format!(
                    "unknown `cron config` subcommand {sub:?} (try `check`)"
                ));
            }
            _ => ("config check", CONFIG_CHECK, rest),
        },
        _ => {
            return Err(format!(
                "unknown cron subcommand {verb:?} (try `arbitrate cron help`)"
            ));
        }
    };

    let mut timeout_nanos = 0;
    let parsed = parse_flags(command, specs, rest, err, |name, value| {
        if name == "timeout" {
            timeout_nanos = super::duration_nanos(value)?;
        }
        Ok(())
    })?;

    match command {
        "create" => create(parsed, out),
        "list" => list(parsed, out),
        "delete" => delete(parsed, out),
        "run" => {
            let name = only_name(command, &parsed)?;
            let explicit_timeout = parsed.explicit("timeout");
            cron_host::with_signals(|cancel| async move {
                writeln!(out, "running cron job {name:?}...").map_err(message)?;
                out.flush().map_err(message)?;
                let paths = Paths::resolve().map_err(message)?;
                let store = cron_host::store(&paths);
                let mut options = cron_host::options(&paths, &cancel, override_options);
                if explicit_timeout {
                    options.run_timeout =
                        u64::try_from(timeout_nanos).ok().map(Duration::from_nanos);
                }
                match run_one_detailed(store, name, options, Some(cancel))
                    .await
                    .map_err(message)?
                {
                    DetailedRunOutcome::SkippedLockHeld => {
                        writeln!(out, "cron job {name:?} skipped (another run is active)")
                            .map_err(message)?;
                    }
                    DetailedRunOutcome::Ran {
                        run_id,
                        status,
                        error,
                        deleted,
                    } => {
                        if deleted {
                            writeln!(
                                out,
                                "cron job {name:?} ran and self-deleted (max_runs was met)"
                            )
                            .map_err(message)?;
                        } else {
                            writeln!(out, "  status: {}", status.as_str()).map_err(message)?;
                            if !error.is_empty() {
                                writeln!(out, "  error:  {error}").map_err(message)?;
                            }
                            if !run_id.is_empty() {
                                writeln!(out, "  run id: {run_id}").map_err(message)?;
                            }
                        }
                    }
                }
                Ok(())
            })
            .await
        }
        "tick" => {
            let verbose = parsed.bool("verbose").unwrap_or(false);
            cron_host::with_signals(|cancel| async move {
                let paths = Paths::resolve().map_err(message)?;
                let store = cron_host::store(&paths);
                let options = cron_host::options(&paths, &cancel, override_options);
                let result = tick(store, options, Some(cancel)).await.map_err(message)?;
                match (result.skipped, result.fired, verbose) {
                    (true, _, true) => {
                        writeln!(out, "tick skipped (tick.lock held by another process)")
                    }
                    (true, _, false) | (false, 0, false) => Ok(()),
                    (false, 0, true) => {
                        writeln!(
                            out,
                            "tick: {} job(s) considered, none due",
                            result.considered
                        )
                    }
                    (false, 1, _) => writeln!(out, "ran 1 cron job"),
                    (false, fired, _) => writeln!(out, "ran {fired} cron jobs"),
                }
                .map_err(message)
            })
            .await
        }
        "config check" => {
            if parsed.bool("probe").unwrap_or(false) {
                cron_host::with_signals(
                    |cancel| async move { config_check(out, Some(&cancel)).await },
                )
                .await
            } else {
                config_check(out, None).await
            }
        }
        _ => unreachable!(),
    }
}

fn message(error: impl Display) -> String {
    error.to_string()
}

fn parse_flags(
    command: &str,
    specs: &[FlagSpec],
    args: &[String],
    err: &mut impl Write,
    validate: impl FnMut(&str, &str) -> Result<(), String>,
) -> Result<FlagParser, String> {
    let definitions: Vec<_> = specs.iter().map(|&(name, kind, _)| (name, kind)).collect();
    let diagnostic = match FlagParser::parse_with(args, &definitions, validate) {
        Ok(parsed) => return Ok(parsed),
        Err(FlagError::Help) => "flag: help requested".into(),
        Err(FlagError::Invalid(diagnostic)) => {
            writeln!(err, "{diagnostic}").map_err(message)?;
            diagnostic
        }
    };
    writeln!(err, "Usage of cron {command}:").map_err(message)?;
    let mut sorted = specs.to_vec();
    sorted.sort_unstable_by_key(|&(name, _, _)| name);
    for (name, kind, help) in sorted {
        let value = match (name, kind) {
            ("timeout", _) => " duration",
            (_, FlagKind::String) => " string",
            (_, FlagKind::Int) => " int",
            (_, FlagKind::Bool) => "",
        };
        writeln!(err, "  -{name}{value}\n      {help}").map_err(message)?;
    }
    Err(diagnostic)
}

fn open_store() -> Result<std::sync::Arc<Store>, String> {
    let paths = Paths::resolve().map_err(message)?;
    Ok(cron_host::store(&paths))
}

fn create(flags: FlagParser, out: &mut impl Write) -> Result<(), String> {
    let autopilot = flags.bool("autopilot").unwrap_or(false);
    let goal = flags.bool("goal").unwrap_or(false);
    if autopilot && goal {
        return Err("cron create: --autopilot and --goal are mutually exclusive".into());
    }
    let prompt = flags.positional.join(" ").trim().to_owned();
    if prompt.is_empty() {
        return Err("cron create: <prompt> required (e.g. `arbitrate cron create --at @daily 'summarise PRs'`)".into());
    }
    let invalid = |error| format!("cron create: {error}");
    let schedule = Schedule::parse(flags.string("at").unwrap_or("@daily")).map_err(invalid)?;
    let notify = validate_notify(flags.string("notify").unwrap_or("always")).map_err(invalid)?;
    let name = flags.string("name").filter(|s| !s.is_empty()).map_or_else(
        || format!("cron-{}", new_run_id(unix_now_secs())),
        str::to_owned,
    );
    validate_name(&name).map_err(invalid)?;
    let max_runs = u32::try_from(flags.int("max-runs").unwrap_or(0))
        .map_err(|_| "cron create: --max-runs must be in 0..=4294967295".to_owned())?;
    let project_root = flags.string("cwd").filter(|s| !s.is_empty()).map_or_else(
        || std::env::home_dir().map_or_else(String::new, |p| p.to_string_lossy().into_owned()),
        str::to_owned,
    );
    let job = open_store()?
        .create(
            Job {
                name,
                schedule,
                prompt,
                project_root,
                created_at: 0,
                next_run_at: None,
                last_run_at: None,
                last_run_id: String::new(),
                last_status: Status::Scheduled,
                last_error: String::new(),
                max_runs,
                run_count: 0,
                yolo: !flags.bool("no-yolo").unwrap_or(false),
                notify,
                autopilot,
                goal,
            },
            CreateOptions {
                force: flags.bool("force").unwrap_or(false),
            },
        )
        .map_err(message)?;
    writeln!(
        out,
        "registered cron job {:?} (next run: {})",
        job.name,
        job.schedule.raw()
    )
    .map_err(message)
}

#[derive(Serialize)]
struct ListedJob<'a> {
    name: &'a str,
    schedule: &'a str,
    prompt: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    project_root: &'a str,
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_run_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_run_at: Option<String>,
    #[serde(skip_serializing_if = "str::is_empty")]
    last_run_id: &'a str,
    last_status: Status,
    #[serde(skip_serializing_if = "str::is_empty")]
    last_error: &'a str,
    #[serde(skip_serializing_if = "is_zero")]
    max_runs: u32,
    #[serde(skip_serializing_if = "is_zero")]
    run_count: u32,
    #[serde(skip_serializing_if = "is_false")]
    yolo: bool,
    notify: &'a str,
    #[serde(skip_serializing_if = "is_false")]
    autopilot: bool,
    #[serde(skip_serializing_if = "is_false")]
    goal: bool,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl<'a> From<&'a Job> for ListedJob<'a> {
    fn from(job: &'a Job) -> Self {
        Self {
            name: &job.name,
            schedule: job.schedule.raw(),
            prompt: &job.prompt,
            project_root: &job.project_root,
            created_at: format_rfc3339_utc(job.created_at),
            next_run_at: job.next_run_at.map(format_rfc3339_utc),
            last_run_at: job.last_run_at.map(format_rfc3339_utc),
            last_run_id: &job.last_run_id,
            last_status: job.last_status,
            last_error: &job.last_error,
            max_runs: job.max_runs,
            run_count: job.run_count,
            yolo: job.yolo,
            notify: job.notify.as_str(),
            autopilot: job.autopilot,
            goal: job.goal,
        }
    }
}

fn list(flags: FlagParser, out: &mut impl Write) -> Result<(), String> {
    let jobs = open_store()?.list().map_err(message)?;
    if flags.bool("json").unwrap_or(false) {
        let jobs = (!jobs.is_empty()).then(|| jobs.iter().map(ListedJob::from).collect::<Vec<_>>());
        serde_json::to_writer_pretty(&mut *out, &jobs).map_err(message)?;
        return writeln!(out).map_err(message);
    }
    if jobs.is_empty() {
        return writeln!(
            out,
            "no cron jobs registered — try `arbitrate cron create --at @daily 'check status'`"
        )
        .map_err(message);
    }
    writeln!(
        out,
        "{:<20} {:<14} {:<20} {:<10} {:>5}  PROMPT",
        "NAME", "SCHEDULE", "NEXT_RUN", "LAST", "RUNS",
    )
    .map_err(message)?;
    for job in jobs {
        let next = job.next_run_at.map(format_rfc3339_utc);
        writeln!(
            out,
            "{:<20} {:<14} {:<20} {:<10} {:>5}  {}",
            truncate(&job.name, 20),
            truncate(job.schedule.raw(), 14),
            next.as_deref().unwrap_or("-"),
            truncate(job.last_status.as_str(), 10),
            job.run_count,
            truncate(&job.prompt, 60),
        )
        .map_err(message)?;
    }
    Ok(())
}

fn truncate(s: &str, width: usize) -> std::borrow::Cow<'_, str> {
    if s.chars().count() <= width {
        return s.into();
    }
    let cutoff = s.char_indices().nth(width - 1).unwrap().0;
    format!("{}…", &s[..cutoff]).into()
}

fn only_name<'a>(command: &str, args: &'a FlagParser) -> Result<&'a str, String> {
    match args.positional.as_slice() {
        [name] => Ok(name),
        _ => Err(format!("cron {command}: exactly one <name> required")),
    }
}

fn delete(flags: FlagParser, out: &mut impl Write) -> Result<(), String> {
    let name = only_name("delete", &flags)?;
    open_store()?.delete(name).map_err(message)?;
    writeln!(out, "deleted cron job {name:?}").map_err(message)
}

async fn config_check(out: &mut impl Write, probe: Option<&CancelSignal>) -> Result<(), String> {
    let config = config::load().map_err(|error| match error {
        ConfigError::Parse { source, .. } => {
            format!(
                "invalid config.json at line {} column {}",
                source.line(),
                source.column()
            )
        }
        other => other.to_string(),
    })?;
    let total = config.push_webhooks.len();
    if total == 0 {
        return writeln!(
            out,
            "no push webhooks configured (push_webhooks in ~/.arbitrate/config.json)"
        )
        .map_err(message);
    }
    let mut failures = 0;
    for (index, target) in config.push_webhooks.iter().enumerate() {
        if probe.is_some_and(CancelSignal::is_cancelled) {
            return Err("cron config check cancelled".into());
        }
        let label = target_label(target);
        let result = match (webhook::validate(target), probe) {
            (Ok(()), Some(cancel)) => webhook::probe(target, cancel)
                .await
                .map_err(|error| format!("probe failed: {error}")),
            (result, _) => result,
        };
        match result {
            Ok(()) => {
                let delivered = if probe.is_some() {
                    " — probe delivered"
                } else {
                    ""
                };
                writeln!(out, "  ✓ [{index}] {label}{delivered}").map_err(message)?;
            }
            Err(error) => {
                failures += 1;
                writeln!(out, "  ✗ [{index}] {label} — {error}").map_err(message)?;
            }
        }
    }
    if failures > 0 {
        return Err(format!(
            "{failures} of {total} webhook(s) failed validation"
        ));
    }
    writeln!(out, "{total} webhook(s) OK").map_err(message)
}

fn target_label(target: &PushWebhook) -> &str {
    match target.format.as_str() {
        "" | "raw" => "HTTP endpoint (raw)",
        "ntfy" => "HTTP endpoint (ntfy)",
        "slack" => "HTTP endpoint (slack)",
        "discord" => "HTTP endpoint (discord)",
        "template" => "HTTP endpoint (template)",
        "feishu" => "Feishu IM recipient (feishu)",
        _ => "webhook (unknown format)",
    }
}
