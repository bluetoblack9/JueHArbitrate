//! Audited read-only Git queries.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt};

use super::file_query::check_cancelled;
use super::references::resolve_executable;
use crate::cancel::{CancelSignal, ExecContext};
use crate::permission::{Action, Display, Kind, PermissionError, Workflow};
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, floor_char_boundary, missing_field,
    truncate_args, unmarshal_strict,
};

const NAME: &str = "git";
const FIELDS: &[&str] = &["subcommand", "args", "max_lines"];
const TIMEOUT: Duration = Duration::from_secs(30);
const STDOUT_LIMIT: usize = 64 * 1024;
const STDERR_LIMIT: usize = 4096;
const SCHEMA: &str = r#"{
  "type":"object",
  "properties":{
    "subcommand":{"type":"string","description":"Audited Git query such as log, status, diff, show, or blame."},
    "args":{"type":"array","items":{"type":"string"},"description":"One Git argument per element. Put -- before paths."},
    "max_lines":{"type":"integer","description":"Output line cap. Defaults to 100 and is capped at 500."}
  },
  "required":["subcommand"],"additionalProperties":false
}"#;

pub struct Git {
    executor: Arc<dyn GitExecutor>,
}

impl Default for Git {
    fn default() -> Self {
        Self::new()
    }
}

impl Git {
    pub fn new() -> Self {
        let path_dirs = std::env::var_os("PATH")
            .map(|path| {
                std::env::split_paths(&path)
                    .filter(|dir| dir.is_absolute())
                    .collect()
            })
            .unwrap_or_default();
        Self::with_executor(Arc::new(SystemGit { path_dirs }))
    }

    pub fn with_executor(executor: Arc<dyn GitExecutor>) -> Self {
        Self { executor }
    }

    async fn query(&self, ctx: &ExecContext, raw: &str) -> Result<String, ToolError> {
        let args: Args = unmarshal_strict(NAME, raw, FIELDS)?;
        if args.subcommand.trim().is_empty() {
            return Err(missing_field(NAME, "subcommand", raw, FIELDS));
        }
        let query = Query::audit(&args.subcommand, args.args)?;
        check_cancelled(ctx)?;
        let action = Action {
            kind: Kind::Git,
            path: None,
            command: Some(query.subcommand.clone()),
            read_only: true,
            display: Display::default(),
        };
        let permit = ctx.policy().authorize_effect(&action).await?;
        if query.remote.is_some() && permit.workflow() != Workflow::PlanExecute {
            return Err(
                PermissionError::denied("git ls-remote requires plan execution mode").into(),
            );
        }
        let cwd = permit.cwd().to_owned();
        let effect_ctx = ctx.clone();
        let before_spawn = Arc::new(move || {
            check_cancelled(&effect_ctx)?;
            permit.verify()?;
            Ok(())
        });
        let env = git_env(query.remote.is_some());
        let request = GitRequest {
            argv: query.argv,
            cwd,
            env,
            cancel: ctx.cancel().cloned(),
            subcommand: query.subcommand.clone(),
            remote: query.remote,
            before_spawn,
        };
        request.check_before_spawn()?;
        let execute = tokio::time::timeout(TIMEOUT, self.executor.execute(request));
        let outcome = if let Some(cancel) = ctx.cancel() {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(ToolError::Cancelled("git query".into())),
                result = execute => result,
            }
        } else {
            execute.await
        };
        let response = outcome.map_err(|_| {
            ToolError::Execution(format!(
                "git {}: timed out after 30 seconds",
                query.subcommand
            ))
        })??;
        check_cancelled(ctx)?;
        if !response.success {
            let detail = if response.stderr.is_empty() {
                &response.stdout
            } else {
                &response.stderr
            };
            return Err(ToolError::Execution(format!(
                "git {} failed: {}",
                query.subcommand,
                truncate_args(String::from_utf8_lossy(detail).trim(), STDERR_LIMIT)
            )));
        }
        let limit = if args.max_lines <= 0 {
            100
        } else {
            args.max_lines.min(500) as usize
        };
        Ok(render(
            response,
            limit,
            query.duplicate.then_some(query.subcommand.as_str()),
        ))
    }
}

impl Tool for Git {
    fn name(&self) -> &str {
        NAME
    }
    fn description(&self) -> &str {
        "Run an audited read-only Git query. Local queries are allowed during plan analysis. Put -- before path filters."
    }
    fn schema_json(&self) -> &str {
        SCHEMA
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn plan_analyze_check(&self, raw: &str) -> PlanAnalyzeDecision {
        if unmarshal_strict::<Args>(NAME, raw, FIELDS)
            .is_ok_and(|args| args.subcommand == "ls-remote")
        {
            PlanAnalyzeDecision::Deny {
                reason: "git ls-remote is unavailable during plan analysis".into(),
                hint: None,
            }
        } else {
            PlanAnalyzeDecision::DelegateToToolCheck
        }
    }
    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(self.query(ctx, raw))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    #[serde(default)]
    subcommand: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    max_lines: i64,
}

/// A fully audited, shell-free invocation. The system launcher adds its own bound repository.
pub struct GitRequest {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(OsString, OsString)>,
    pub cancel: Option<CancelSignal>,
    subcommand: String,
    remote: Option<(usize, String)>,
    before_spawn: Arc<dyn Fn() -> Result<(), ToolError> + Send + Sync>,
}

impl GitRequest {
    pub fn check_before_spawn(&self) -> Result<(), ToolError> {
        (self.before_spawn)()
    }
}

pub struct GitOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
}

pub type GitFuture<'a> = Pin<Box<dyn Future<Output = Result<GitOutput, ToolError>> + Send + 'a>>;

pub trait GitExecutor: Send + Sync {
    fn execute(&self, request: GitRequest) -> GitFuture<'_>;
}

struct Query {
    subcommand: String,
    argv: Vec<String>,
    duplicate: bool,
    remote: Option<(usize, String)>,
}

impl Query {
    fn audit(sub: &str, mut args: Vec<String>) -> Result<Self, ToolError> {
        if !matches!(
            sub,
            "log"
                | "diff"
                | "show"
                | "status"
                | "blame"
                | "branch"
                | "tag"
                | "rev-parse"
                | "ls-files"
                | "ls-tree"
                | "cat-file"
                | "shortlog"
                | "describe"
                | "reflog"
                | "ls-remote"
        ) {
            return Err(invalid("subcommand is outside the read-only whitelist"));
        }
        let duplicate = args.first().is_some_and(|arg| arg == sub);
        if duplicate {
            args.remove(0);
        }
        if args.len() > 128
            || args
                .iter()
                .any(|arg| arg.len() > 4096 || arg.is_empty() || arg.chars().any(char::is_control))
        {
            return Err(invalid("too many, oversized, or malformed arguments"));
        }
        let mut argv: Vec<String> = [
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "color.ui=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.hooksPath=",
            "-c",
            "submodule.recurse=false",
            "-c",
            "log.showSignature=false",
            "-c",
            "credential.helper=",
            "-c",
            "http.followRedirects=false",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        argv.push(sub.to_owned());
        // Prevent drivers configured in attributes from running diff or text conversion.
        if matches!(sub, "log" | "diff" | "show") {
            argv.extend(["--no-ext-diff", "--no-textconv"].map(str::to_owned));
        }
        if matches!(sub, "diff" | "status") {
            argv.push("--ignore-submodules=all".into());
        }
        let remote = if sub == "ls-remote" {
            audit_remote(&args, &mut argv)?
        } else {
            audit_local(sub, &args, &mut argv)?;
            None
        };
        Ok(Self {
            subcommand: sub.into(),
            argv,
            duplicate,
            remote,
        })
    }
}

fn invalid(reason: &str) -> ToolError {
    ToolError::InvalidArgs(format!("git: {reason}"))
}

fn audit_local(sub: &str, args: &[String], argv: &mut Vec<String>) -> Result<(), ToolError> {
    let (mode, args) = if sub == "reflog" {
        let mode = args
            .first()
            .map(String::as_str)
            .filter(|arg| !arg.starts_with('-'))
            .unwrap_or("show");
        if !matches!(mode, "show" | "exists" | "list") {
            return Err(invalid("reflog supports show, exists and list queries"));
        }
        argv.push(mode.into());
        let tail = if args.first().is_some_and(|arg| arg == mode) {
            &args[1..]
        } else {
            args
        };
        (mode, tail)
    } else {
        ("", args)
    };
    let mut before = Vec::new();
    let mut after = None;
    let mut list_filter = false;
    let mut object_mode = false;
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        i += 1;
        if arg == "--" {
            if !matches!(
                sub,
                "log" | "diff" | "show" | "status" | "blame" | "ls-files" | "ls-tree" | "shortlog"
            ) {
                return Err(invalid("this query does not take paths"));
            }
            let paths = &args[i..];
            if paths.iter().any(|path| !valid_path(path)) {
                return Err(invalid("paths must stay relative to the working directory"));
            }
            after = Some(paths);
            break;
        }
        if !arg.starts_with('-') {
            before.push(arg.as_str());
            continue;
        }
        if sub == "cat-file" {
            if object_mode || !matches!(arg.as_str(), "-p" | "-t" | "-s" | "-e") {
                return Err(invalid("cat-file requires one of -p, -t, -s, or -e"));
            }
            object_mode = true;
            argv.push(arg.clone());
            continue;
        }
        let (flag, attached) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(key, value)| (key, Some(value)));
        list_filter |= matches!((sub, flag), ("branch", "--list") | ("tag", "--list" | "-l"));
        let kind = option_kind(sub, mode, flag)
            .ok_or_else(|| invalid("option is outside the query allowlist"))?;
        match (kind, attached) {
            (ValueKind::None, None) => {}
            (ValueKind::None, Some(_)) => return Err(invalid("option does not accept a value")),
            (ValueKind::Optional(kind), Some(value)) => check_value(kind, value)?,
            (ValueKind::Optional(_), None) => {}
            (ValueKind::Required(kind), Some(value)) => check_value(kind, value)?,
            (ValueKind::Required(kind), None) => {
                let value = args
                    .get(i)
                    .ok_or_else(|| invalid("option requires a value"))?;
                check_value(kind, value)?;
                if flag.starts_with("--") {
                    argv.push(format!("{flag}={value}"));
                } else {
                    argv.extend([arg.clone(), value.clone()]);
                }
                i += 1;
                continue;
            }
        }
        argv.push(arg.clone());
    }

    let paths = after.unwrap_or(&[]);
    match sub {
        "branch" | "tag" => {
            if !before.is_empty()
                && (!list_filter || before.iter().any(|pattern| !valid_pattern(pattern)))
            {
                return Err(invalid(
                    "branch and tag filters require an explicit --list query",
                ));
            }
        }
        "status" | "ls-files" => {
            if !before.is_empty() {
                return Err(invalid("paths must follow --"));
            }
        }
        "cat-file" if !object_mode || before.len() != 1 => {
            return Err(invalid("cat-file requires exactly one object"));
        }
        "ls-tree" if before.len() != 1 => {
            return Err(invalid("ls-tree requires exactly one tree before --"));
        }
        "diff" if before.len() > 2 => return Err(invalid("diff accepts up to two revisions")),
        "reflog" if mode == "list" && !before.is_empty() => {
            return Err(invalid("reflog list takes no revision"));
        }
        "reflog" if mode == "exists" && before.len() != 1 => {
            return Err(invalid("reflog exists requires one ref"));
        }
        "blame" => {
            if after.is_none()
                && let Some(path) = before.pop()
            {
                if !valid_path(path) {
                    return Err(invalid("blame requires a relative path"));
                }
                argv.extend(before.iter().map(|rev| (*rev).into()));
                if before.len() > 1 || before.iter().any(|rev| !valid_revision(rev, false)) {
                    return Err(invalid("blame accepts one revision before the path"));
                }
                argv.extend(["--".to_owned(), path.to_owned()]);
                return Ok(());
            }
            if before.len() > 1 || paths.len() != 1 {
                return Err(invalid("blame requires one path and at most one revision"));
            }
        }
        _ => {}
    }
    if !matches!(sub, "branch" | "tag")
        && before
            .iter()
            .any(|value| !valid_revision(value, matches!(sub, "cat-file" | "show")))
    {
        return Err(invalid("invalid revision or ambiguous file path"));
    }
    if sub == "shortlog" && before.is_empty() && !argv.iter().any(|arg| arg == "--all") {
        before.push("HEAD");
    }
    argv.extend(before.into_iter().map(str::to_owned));
    if after.is_some() || matches!(sub, "log" | "diff" | "show" | "shortlog") {
        argv.push("--".into());
        argv.extend(paths.iter().cloned());
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ValueKind {
    None,
    Optional(Argument),
    Required(Argument),
}
#[derive(Clone, Copy)]
enum Argument {
    Count,
    Revision,
    Range,
    Text,
    Porcelain,
    Untracked,
}

fn option_kind(sub: &str, reflog: &str, option: &str) -> Option<ValueKind> {
    use Argument::*;
    use ValueKind::{Optional, Required};
    let kind = match (sub, option) {
        (
            "log" | "diff" | "show",
            "--oneline" | "--stat" | "--name-only" | "--name-status" | "--no-patch" | "--patch"
            | "-p" | "-s" | "--summary" | "--numstat" | "--shortstat",
        ) => ValueKind::None,
        (
            "log",
            "--all" | "--first-parent" | "--reverse" | "--no-merges" | "--merges" | "--graph"
            | "--follow",
        ) => ValueKind::None,
        ("log" | "show" | "reflog", "-n" | "--max-count" | "--skip")
            if sub != "reflog" || reflog == "show" =>
        {
            Required(Count)
        }
        ("log" | "show" | "reflog", "--format" | "--pretty")
            if sub != "reflog" || reflog == "show" =>
        {
            Required(Text)
        }
        ("log" | "show", "--decorate") => Optional(Text),
        ("reflog", "--oneline" | "--all") if reflog == "show" => ValueKind::None,
        (
            "shortlog",
            "--numbered" | "--summary" | "--email" | "-n" | "-s" | "-e" | "--all"
            | "--first-parent" | "--no-merges" | "--merges",
        ) => ValueKind::None,
        ("shortlog", "--max-count" | "--skip") => Required(Count),
        (
            "diff",
            "--cached"
            | "--staged"
            | "--check"
            | "--exit-code"
            | "--quiet"
            | "--no-renames"
            | "-w"
            | "--ignore-space-change",
        ) => ValueKind::None,
        ("diff" | "log" | "show", "-U" | "--unified") => Required(Count),
        (
            "status",
            "--short" | "-s" | "--branch" | "-b" | "--show-stash" | "-uno" | "-unormal" | "-uall",
        ) => ValueKind::None,
        ("status", "--porcelain") => Optional(Porcelain),
        ("status", "--untracked-files" | "-u") => Optional(Untracked),
        (
            "blame",
            "--porcelain" | "--line-porcelain" | "--incremental" | "--show-name" | "--show-number"
            | "--root" | "-w" | "-M",
        ) => ValueKind::None,
        ("blame", "-L") => Required(Range),
        (
            "branch",
            "--show-current" | "--list" | "--all" | "--remotes" | "--verbose" | "-a" | "-r" | "-v"
            | "-vv",
        ) => ValueKind::None,
        ("tag", "--list" | "-l") => ValueKind::None,
        (
            "branch" | "tag",
            "--contains" | "--no-contains" | "--merged" | "--no-merged" | "--points-at",
        ) => Required(Revision),
        ("branch" | "tag", "--sort" | "--format") => Required(Text),
        (
            "rev-parse",
            "--verify"
            | "--short"
            | "--quiet"
            | "-q"
            | "--show-toplevel"
            | "--show-prefix"
            | "--git-dir"
            | "--absolute-git-dir"
            | "--is-inside-work-tree"
            | "--is-bare-repository"
            | "--abbrev-ref",
        ) => ValueKind::None,
        (
            "ls-files",
            "--cached" | "--stage" | "-s" | "--others" | "-o" | "--exclude-standard" | "--modified"
            | "-m" | "--deleted" | "-d" | "--unmerged" | "-u",
        ) => ValueKind::None,
        (
            "ls-tree",
            "-r" | "-d" | "-t" | "-l" | "--name-only" | "--name-status" | "--full-name"
            | "--full-tree",
        ) => ValueKind::None,
        (
            "describe",
            "--all" | "--tags" | "--always" | "--long" | "--exact-match" | "--contains",
        ) => ValueKind::None,
        ("describe", "--abbrev" | "--candidates") => Required(Count),
        _ => return None,
    };
    Some(kind)
}

fn check_value(kind: Argument, value: &str) -> Result<(), ToolError> {
    let numeric =
        |value: &str| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
    let valid = match kind {
        Argument::Count => {
            value.parse::<u32>().is_ok_and(|count| count <= 100_000) && numeric(value)
        }
        Argument::Revision => valid_revision(value, false),
        Argument::Range => value.split(',').count() <= 2 && value.split(',').all(numeric),
        Argument::Text => !value.is_empty() && !value.starts_with('-'),
        Argument::Porcelain => matches!(value, "v1" | "v2" | "1" | "2"),
        Argument::Untracked => matches!(value, "no" | "normal" | "all"),
    };
    if valid {
        Ok(())
    } else {
        Err(invalid("invalid value for query option"))
    }
}

fn valid_revision(value: &str, object_path: bool) -> bool {
    if let Some((revision, path)) = value.split_once(':') {
        return object_path && valid_revision(revision, false) && valid_path(path);
    }
    !value.is_empty()
        && !value.starts_with(['-', '/', '.'])
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-~^@{}+".contains(&byte))
        && !value.split('/').any(|part| part == "..")
}

fn valid_path(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with(['/', '\\', ':'])
        && !value.contains(':')
        && !value
            .split(['/', '\\'])
            .any(|part| part == ".." || part.eq_ignore_ascii_case(".git"))
}

fn valid_pattern(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with(['-', '/'])
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-?*[]".contains(&byte))
}

fn audit_remote(
    args: &[String],
    argv: &mut Vec<String>,
) -> Result<Option<(usize, String)>, ToolError> {
    let mut position = None;
    for arg in args {
        if arg.starts_with('-') {
            if position.is_some()
                || !matches!(
                    arg.as_str(),
                    "--heads" | "--tags" | "--refs" | "--symref" | "--exit-code" | "--quiet" | "-q"
                )
            {
                return Err(invalid("unsupported ls-remote option"));
            }
        } else if position.is_none() {
            if !valid_pattern(arg) && !https_url(arg) {
                return Err(invalid(
                    "ls-remote requires a named HTTPS remote or public HTTPS URL",
                ));
            }
            position = Some((argv.len(), arg.clone()));
        } else if !valid_pattern(arg) {
            return Err(invalid("invalid ls-remote ref filter"));
        }
        argv.push(arg.clone());
    }
    let Some(remote) = position else {
        return Err(invalid("ls-remote requires a remote argument"));
    };
    Ok(Some(remote))
}

fn https_url(value: &str) -> bool {
    reqwest::Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

struct SystemGit {
    path_dirs: Vec<PathBuf>,
}

impl GitExecutor for SystemGit {
    fn execute(&self, mut request: GitRequest) -> GitFuture<'_> {
        Box::pin(async move {
            request.check_before_spawn()?;
            let cwd = request.cwd.clone();
            let remote = request.remote.clone();
            let repo = tokio::task::spawn_blocking(move || inspect_repo(&cwd))
                .await
                .map_err(|_| ToolError::Execution("git: repository inspection failed".into()))??;
            if let Some((index, name)) = remote {
                if !https_url(&name) {
                    let url = repo
                        .as_ref()
                        .and_then(|repo| repo.remotes.get(&name))
                        .filter(|url| https_url(url))
                        .ok_or_else(|| {
                            ToolError::Execution(
                                "git ls-remote: configured remote is not an audited HTTPS origin"
                                    .into(),
                            )
                        })?;
                    request.argv[index] = url.clone();
                }
            } else if repo.is_none() {
                return Err(ToolError::Execution(
                    "git: not a supported working-tree repository".into(),
                ));
            }
            let executable = resolve_executable(&self.path_dirs, "git").ok_or_else(|| {
                ToolError::Execution(
                    "git executable was not found in absolute PATH directories".into(),
                )
            })?;
            let mut command = tokio::process::Command::new(executable);
            command
                .current_dir(&request.cwd)
                .env_clear()
                .envs(request.env.iter().cloned())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            if let Some(repo) = &repo {
                command
                    .arg("--git-dir")
                    .arg(&repo.git_dir)
                    .arg("--work-tree")
                    .arg(&repo.root);
            }
            command.args(&request.argv);
            request.check_before_spawn()?;
            let mut child = command
                .spawn()
                .map_err(|err| run_error(&request.subcommand, err))?;
            let stdout = child.stdout.take().expect("piped stdout");
            let stderr = child.stderr.take().expect("piped stderr");
            let ((stdout, out_truncated), (stderr, err_truncated), status) = tokio::try_join!(
                collect(stdout, STDOUT_LIMIT),
                collect(stderr, STDERR_LIMIT),
                child.wait()
            )
            .map_err(|err| run_error(&request.subcommand, err))?;
            Ok(GitOutput {
                success: status.success(),
                stdout,
                stderr,
                truncated: out_truncated || err_truncated,
            })
        })
    }
}

fn run_error(sub: &str, error: io::Error) -> ToolError {
    ToolError::Execution(format!("git {sub}: process failed ({})", error.kind()))
}

async fn collect(mut input: impl AsyncRead + Unpin, limit: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut output = Vec::new();
    let mut truncated = false;
    let mut chunk = [0; 8192];
    loop {
        let n = input.read(&mut chunk).await?;
        if n == 0 {
            return Ok((output, truncated));
        }
        let keep = n.min(limit.saturating_sub(output.len()));
        output.extend_from_slice(&chunk[..keep]);
        truncated |= n > keep;
    }
}

fn git_env(remote: bool) -> Vec<(OsString, OsString)> {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut values: Vec<_> = [
        ("LC_ALL", "C"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", null),
        ("GIT_OPTIONAL_LOCKS", "0"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_ATTR_NOSYSTEM", "1"),
        ("GIT_NO_REPLACE_OBJECTS", "1"),
        ("GIT_NO_LAZY_FETCH", "1"),
        ("GIT_ALLOW_PROTOCOL", if remote { "https" } else { "" }),
    ]
    .into_iter()
    .map(|(key, value)| (key.into(), value.into()))
    .collect();
    if cfg!(windows)
        && let Some(root) = std::env::var_os("SystemRoot")
    {
        values.push(("SystemRoot".into(), root));
    }
    values
}

struct Repository {
    root: PathBuf,
    git_dir: PathBuf,
    remotes: std::collections::HashMap<String, String>,
}

// This inspection and the fixed argv/environment cover a stable repository. Git
// reopens configuration and metadata by path in the child, so an external
// writer replacing them during the query is outside this audit's guarantee.
fn inspect_repo(cwd: &Path) -> Result<Option<Repository>, ToolError> {
    let absolute = arbitrate_core::paths::canonical_project_root(cwd)
        .map_err(|err| run_error("inspect", err))?;
    for root in absolute.ancestors() {
        let git_dir = root.join(".git");
        let metadata = match fs::symlink_metadata(&git_dir) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(run_error("inspect", err)),
        };
        if !metadata.is_dir() || is_link(&metadata) {
            return Err(repository_error(
                "linked and redirected Git metadata is unavailable to this tool",
            ));
        }
        for entry in [
            "commondir",
            "config.worktree",
            "objects/info/alternates",
            "objects/info/http-alternates",
        ] {
            match fs::symlink_metadata(git_dir.join(entry)) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(run_error("inspect", err)),
                Ok(_) => {
                    return Err(repository_error(
                        "Git metadata redirects or supplies external objects",
                    ));
                }
            }
        }
        for dir in ["objects", "objects/info", "objects/pack"] {
            let metadata =
                fs::symlink_metadata(git_dir.join(dir)).map_err(|err| run_error("inspect", err))?;
            if !metadata.is_dir() || is_link(&metadata) {
                return Err(repository_error("Git object storage is redirected"));
            }
        }
        for entry in
            fs::read_dir(git_dir.join("objects/pack")).map_err(|err| run_error("inspect", err))?
        {
            let entry = entry.map_err(|err| run_error("inspect", err))?;
            if entry
                .path()
                .extension()
                .is_some_and(|ext| ext == "promisor")
                || is_link(
                    &fs::symlink_metadata(entry.path()).map_err(|err| run_error("inspect", err))?,
                )
            {
                return Err(repository_error(
                    "Git object state relies on a promisor or redirected pack",
                ));
            }
        }
        let remotes = inspect_config(&git_dir.join("config"))?;
        return Ok(Some(Repository {
            root: root.to_owned(),
            git_dir,
            remotes,
        }));
    }
    Ok(None)
}

fn repository_error(reason: &str) -> ToolError {
    ToolError::Execution(format!(
        "git: unsupported repository configuration: {reason}"
    ))
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn inspect_config(path: &Path) -> Result<std::collections::HashMap<String, String>, ToolError> {
    const CONFIG_LIMIT: usize = 64 * 1024;
    let metadata = fs::symlink_metadata(path).map_err(|err| run_error("inspect", err))?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(repository_error("config must be an ordinary local file"));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file: File = options
        .open(path)
        .map_err(|err| run_error("inspect", err))?;
    if !file
        .metadata()
        .is_ok_and(|meta| meta.is_file() && !is_link(&meta))
    {
        return Err(repository_error("config is no longer a regular local file"));
    }
    let mut bytes = Vec::new();
    file.take((CONFIG_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|err| run_error("inspect", err))?;
    if bytes.len() > CONFIG_LIMIT {
        return Err(repository_error("config exceeds the inspection budget"));
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| repository_error("config must be UTF-8"))?;
    let mut remotes = std::collections::HashMap::new();
    let (mut group, mut subsection) = (String::new(), "");
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.contains('\\') || line.chars().any(|ch| ch.is_control() && ch != '\t') {
            return Err(repository_error("unrecognized escape or continuation"));
        }
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            let (section, name) = section
                .split_once(char::is_whitespace)
                .unwrap_or((section, ""));
            group = section.to_ascii_lowercase();
            subsection = name.trim().trim_matches('"');
            if !matches!(
                group.as_str(),
                "core"
                    | "extensions"
                    | "user"
                    | "commit"
                    | "remote"
                    | "branch"
                    | "submodule"
                    | "init"
            ) {
                return Err(repository_error(
                    "unrecognized configuration section or external helper",
                ));
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(repository_error(
                "configuration entry must have an explicit value",
            ));
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().trim_matches('"');
        let allowed = match (group.as_str(), key.as_str()) {
            ("core", "repositoryformatversion") => matches!(value, "0" | "1"),
            ("core", "bare") => value.eq_ignore_ascii_case("false"),
            (
                "core",
                "filemode" | "logallrefupdates" | "ignorecase" | "precomposeunicode" | "symlinks"
                | "autocrlf" | "safecrlf" | "eol" | "quotepath" | "protecthfs" | "protectntfs",
            ) => true,
            // The higher-priority command-line value disables the monitor.
            ("core", "fsmonitor") => true,
            ("extensions", "objectformat") => matches!(value, "sha1" | "sha256"),
            ("user", "name" | "email" | "signingkey")
            | ("commit", "gpgsign")
            | ("init", "defaultbranch") => true,
            ("remote", "url") => {
                if valid_pattern(subsection)
                    && remotes
                        .insert(subsection.to_owned(), value.to_owned())
                        .is_some()
                {
                    return Err(repository_error("remote has more than one URL"));
                }
                true
            }
            ("remote", "fetch" | "pushurl" | "push" | "tagopt")
            | ("branch", "remote" | "merge" | "description" | "rebase" | "pushremote")
            | ("submodule", "url" | "active" | "branch") => true,
            _ => false,
        };
        if !allowed {
            return Err(repository_error(
                "entry may change query behavior or run an external helper",
            ));
        }
    }
    Ok(remotes)
}

fn render(response: GitOutput, max_lines: usize, duplicate: Option<&str>) -> String {
    let mut output = duplicate.map_or_else(String::new, |sub| {
        format!("note: dropped repeated subcommand {sub:?} from args.\n")
    });
    let mut truncated = response.truncated;
    let stdout = String::from_utf8_lossy(&response.stdout);
    let stderr = String::from_utf8_lossy(&response.stderr);
    let extra = (!stderr.trim().is_empty()).then_some("--- stderr ---");
    let lines = stdout.lines().chain(extra).chain(stderr.trim_end().lines());
    let budget = STDOUT_LIMIT - 100;
    for (index, line) in lines.enumerate() {
        if index >= max_lines {
            truncated = true;
            break;
        }
        if index > 0 {
            output.push('\n');
        }
        let available = budget.saturating_sub(output.len());
        if line.len() > available {
            let end = floor_char_boundary(line, available);
            output.push_str(&line[..end]);
            truncated = true;
            break;
        }
        output.push_str(line);
    }
    if truncated {
        output.push_str(
            "\n... (truncated; narrow the query with a path filter or a smaller revision range)",
        );
    }
    output
}
