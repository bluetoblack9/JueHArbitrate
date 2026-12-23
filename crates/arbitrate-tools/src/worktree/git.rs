use crate::cancel::CancelSignal;
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::oneshot;

pub(super) type GitFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const ABORT_GRACE: Duration = Duration::from_secs(2);
const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;

pub(super) trait GitRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        cwd: &'a Path,
        args: &'a [OsString],
        index: Option<&'a Path>,
        stdin: &'a [u8],
        cancel: &'a CancelSignal,
    ) -> GitFuture<'a, Output>;

    fn prepare<'a>(
        &'a self,
        cwd: &'a Path,
        command: &'a str,
        cancel: &'a CancelSignal,
    ) -> GitFuture<'a, Box<dyn RefTransaction>>;
}

pub(super) trait RefTransaction: Send {
    fn finish<'a>(self: Box<Self>, commit: bool, cancel: &'a CancelSignal) -> GitFuture<'a, ()>;
}

pub(super) struct Git;

impl GitRunner for Git {
    fn run<'a>(
        &'a self,
        cwd: &'a Path,
        args: &'a [OsString],
        index: Option<&'a Path>,
        stdin: &'a [u8],
        cancel: &'a CancelSignal,
    ) -> GitFuture<'a, Output> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("Git operation cancelled".into());
            }
            let operation = args
                .first()
                .map_or_else(|| "command".into(), |a| a.to_string_lossy());
            let mut child = command(cwd, index)?
                .args(args)
                .spawn()
                .map_err(|error| format!("git {operation}: start: {error}"))?;
            let mut input = child.stdin.take().expect("piped stdin");
            let stdout = child.stdout.take().expect("piped stdout");
            let stderr = child.stderr.take().expect("piped stderr");
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => Err(format!("git {operation}: cancelled")),
                () = tokio::time::sleep(COMMAND_TIMEOUT) => Err(format!("git {operation}: timed out")),
                outcome = async {
                    let write = async move {
                        let sent = input.write_all(stdin).await;
                        drop(input);
                        sent
                    };
                    let (sent, stdout, stderr, status) = tokio::join!(
                        write, collect(stdout), collect(stderr), child.wait()
                    );
                    let status = status?;
                    if status.success() {
                        sent?;
                    }
                    Ok::<_, io::Error>(Output { status, stdout: stdout?, stderr: stderr? })
                } => outcome.map_err(|error| format!("git {operation}: {error}")),
            };
            if result.is_err() {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
            result
        })
    }

    fn prepare<'a>(
        &'a self,
        cwd: &'a Path,
        instruction: &'a str,
        cancel: &'a CancelSignal,
    ) -> GitFuture<'a, Box<dyn RefTransaction>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("git update-ref: cancelled".into());
            }
            if !(instruction.starts_with("delete ") || instruction.starts_with("verify "))
                || instruction.bytes().any(|byte| byte.is_ascii_control())
            {
                return Err("git update-ref: invalid transaction instruction".into());
            }
            let child = command(cwd, None)?
                .args(["update-ref", "--no-deref", "--stdin"])
                .spawn()
                .map_err(|error| format!("git update-ref: start: {error}"))?;
            let (ready_tx, ready_rx) = oneshot::channel();
            let (finish_tx, finish_rx) = oneshot::channel();
            let worker = tokio::spawn(transaction_worker(
                child,
                format!("start\n{instruction}\nprepare\n"),
                ready_tx,
                finish_rx,
                cancel.clone(),
            ));
            match ready_rx.await {
                Ok(Ok(())) => {
                    Ok(Box::new(Transaction { finish_tx, worker }) as Box<dyn RefTransaction>)
                }
                Ok(Err(error)) => {
                    let _ = worker.await;
                    Err(error)
                }
                Err(_) => task_result(worker)
                    .await
                    .and(Err("git update-ref: no prepare response".into())),
            }
        })
    }
}

struct Transaction {
    finish_tx: oneshot::Sender<bool>,
    worker: tokio::task::JoinHandle<Result<(), String>>,
}

impl RefTransaction for Transaction {
    fn finish<'a>(self: Box<Self>, commit: bool, cancel: &'a CancelSignal) -> GitFuture<'a, ()> {
        Box::pin(async move {
            let Self { finish_tx, worker } = *self;
            let cancelled = cancel.is_cancelled();
            let _ = finish_tx.send(commit && !cancelled);
            task_result(worker).await?;
            if cancelled {
                return Err("git update-ref: cancelled".into());
            }
            Ok(())
        })
    }
}

async fn task_result(worker: tokio::task::JoinHandle<Result<(), String>>) -> Result<(), String> {
    worker
        .await
        .map_err(|error| format!("git update-ref: transaction worker: {error}"))?
}

async fn transaction_worker(
    mut child: Child,
    start: String,
    mut ready: oneshot::Sender<Result<(), String>>,
    finish: oneshot::Receiver<bool>,
    cancel: CancelSignal,
) -> Result<(), String> {
    let mut input = Some(child.stdin.take().expect("piped stdin"));
    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let stderr = tokio::spawn(collect(child.stderr.take().expect("piped stderr")));
    let deadline = tokio::time::sleep(COMMAND_TIMEOUT);
    tokio::pin!(deadline);

    let prepared = tokio::select! {
        biased;
        () = cancel.cancelled() => Err("git update-ref: cancelled".into()),
        () = &mut deadline => Err("git update-ref: prepare timed out".into()),
        () = ready.closed() => Err("git update-ref: prepare abandoned".into()),
        result = async {
            let input = input.as_mut().expect("open transaction");
            input.write_all(start.as_bytes()).await.map_err(transaction_io)?;
            expect_response(&mut stdout, b"start: ok\n").await?;
            expect_response(&mut stdout, b"prepare: ok\n").await
        } => result,
    };

    let mut finish_error = None;
    let mut ready_to_report = Some(ready);
    let commit = match prepared {
        Ok(()) => {
            let notified = ready_to_report
                .take()
                .expect("prepare notifier")
                .send(Ok(()))
                .is_ok();
            if notified {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        finish_error = Some("git update-ref: cancelled".to_owned());
                        false
                    }
                    () = &mut deadline => {
                        finish_error = Some("git update-ref: prepared transaction timed out".to_owned());
                        false
                    }
                    decision = finish => decision.unwrap_or(false),
                }
            } else {
                false
            }
        }
        Err(error) => {
            finish_error = Some(error);
            false
        }
    };

    // Closing stdin also aborts a prepared reference transaction if the abort write fails.
    let response = if commit {
        b"commit: ok\n".as_slice()
    } else {
        b"abort: ok\n".as_slice()
    };
    let command = if commit {
        b"commit\n".as_slice()
    } else {
        b"abort\n".as_slice()
    };
    let settled = tokio::time::timeout(ABORT_GRACE, async {
        let mut input = input.take().expect("open transaction");
        let sent = input.write_all(command).await;
        drop(input);
        let acknowledged = expect_response(&mut stdout, response).await;
        let status = child.wait().await.map_err(transaction_io)?;
        sent.map_err(transaction_io)?;
        acknowledged?;
        if !status.success() {
            return Err(format!("git update-ref: exited with {status}"));
        }
        Ok(())
    })
    .await;

    let settlement_error = match settled {
        Ok(result) => result.err(),
        Err(_) => {
            drop(input);
            let _ = child.kill().await;
            let _ = child.wait().await;
            Some("git update-ref: transaction did not settle after closing stdin; Git lock files may remain".into())
        }
    };
    let stderr = stderr.await.ok().and_then(Result::ok).unwrap_or_default();
    let mut result = match (finish_error, settlement_error) {
        (Some(error), Some(settlement)) => Err(format!("{error}; {settlement}")),
        (Some(error), None) | (None, Some(error)) => Err(error),
        (None, None) => Ok(()),
    };
    if let Err(error) = &mut result
        && !stderr.is_empty()
    {
        error.push_str(": ");
        error.push_str(String::from_utf8_lossy(&stderr).trim());
    }
    if let Some(ready) = ready_to_report {
        let _ = ready.send(result.clone());
    }
    result
}

fn transaction_io(error: io::Error) -> String {
    format!("git update-ref: {error}")
}

async fn expect_response(
    stdout: &mut BufReader<ChildStdout>,
    expected: &[u8],
) -> Result<(), String> {
    let mut response = vec![0; expected.len()];
    stdout
        .read_exact(&mut response)
        .await
        .map_err(transaction_io)?;
    if response != expected {
        return Err(format!(
            "git update-ref: unexpected transaction response {response:?}"
        ));
    }
    Ok(())
}

async fn collect(mut reader: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 8192];
    let mut truncated = false;
    loop {
        let n = reader.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        let keep = n.min(OUTPUT_LIMIT.saturating_sub(bytes.len()));
        bytes.extend_from_slice(&buffer[..keep]);
        truncated |= keep != n;
    }
    if truncated {
        return Err(io::Error::other("Git output exceeded the capture limit"));
    }
    Ok(bytes)
}

fn command(cwd: &Path, index: Option<&Path>) -> Result<Command, String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let executable = std::env::split_paths(&path)
        .filter(|entry| entry.is_absolute())
        .map(|entry| entry.join(if cfg!(windows) { "git.exe" } else { "git" }))
        .find(|entry| executable(entry))
        .ok_or("Git executable was not found in absolute PATH directories")?;
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = Command::new(executable);
    command
        .current_dir(cwd)
        .env_clear()
        .envs([
            ("LC_ALL", "C"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", null),
            ("GIT_ATTR_NOSYSTEM", "1"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("GIT_ALLOW_PROTOCOL", ""),
            ("GIT_AUTHOR_NAME", "Arbitrate"),
            ("GIT_AUTHOR_EMAIL", "arbitrate@localhost"),
            ("GIT_COMMITTER_NAME", "Arbitrate"),
            ("GIT_COMMITTER_EMAIL", "arbitrate@localhost"),
        ])
        .arg("--no-pager")
        .arg("--literal-pathspecs")
        .arg("-c")
        .arg(format!("core.hooksPath={null}"))
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "submodule.recurse=false",
            "-c",
            "core.splitIndex=false",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if cfg!(windows)
        && let Some(root) = std::env::var_os("SystemRoot")
    {
        command.env("SystemRoot", root);
    }
    if let Some(index) = index {
        if !index.is_absolute() {
            return Err("temporary Git index must be absolute".into());
        }
        command.env("GIT_INDEX_FILE", index);
    }
    Ok(command)
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

pub(super) async fn check_config(
    git: &dyn GitRunner,
    cwd: &Path,
    cancel: &CancelSignal,
) -> Result<(), String> {
    check_config_inner(git, cwd, false, cancel).await
}

async fn check_config_inner(
    git: &dyn GitRunner,
    cwd: &Path,
    allow_worktree: bool,
    cancel: &CancelSignal,
) -> Result<(), String> {
    let output = inspect(
        git,
        cwd,
        &["config", "--null", "--name-only", "--list"],
        cancel,
    )
    .await?;
    if !output.is_empty() && !output.ends_with(b"\0") {
        return Err("git config: incomplete configuration output".into());
    }
    for entry in output.split(|byte| *byte == 0) {
        if entry == b"core.worktree" && !allow_worktree {
            return Err("Git repository redirects its worktree via core.worktree".into());
        }
        if entry.starts_with(b"filter.")
            && [b".clean".as_slice(), b".smudge", b".process"]
                .iter()
                .any(|key| entry.ends_with(key))
        {
            return Err("Git repository configures an external content filter".into());
        }
    }
    Ok(())
}

async fn inspect(
    git: &dyn GitRunner,
    cwd: &Path,
    args: &[&str],
    cancel: &CancelSignal,
) -> Result<Vec<u8>, String> {
    let argv: Vec<_> = args.iter().map(OsString::from).collect();
    let output = git.run(cwd, &argv, None, b"", cancel).await?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

/// Git status can invoke status in each populated gitlink, using its own config.
pub(super) async fn check_submodule_config(
    git: &dyn GitRunner,
    cwd: &Path,
    cancel: &CancelSignal,
) -> Result<(), String> {
    use super::parse::{canonical, line};
    use std::collections::HashSet;

    let root = inspect(git, cwd, &["rev-parse", "--show-toplevel"], cancel).await?;
    let mut pending = Vec::new();
    let mut seen = HashSet::new();
    let mut queue = vec![canonical(Path::new(line(&root)?))?];
    while let Some(tree) = queue.pop() {
        let index = inspect(git, &tree, &["ls-files", "--stage", "-z"], cancel).await?;
        if !index.is_empty() && !index.ends_with(b"\0") {
            return Err("git ls-files: incomplete index output".into());
        }
        pending.clear();
        for entry in index
            .split(|byte| *byte == 0)
            .filter(|row| row.starts_with(b"160000 "))
        {
            let tab = entry
                .iter()
                .position(|byte| *byte == b'\t')
                .ok_or("malformed submodule index entry")?;
            let name = std::str::from_utf8(&entry[tab + 1..])
                .map_err(|_| "unrepresentable submodule path")?;
            let relative = Path::new(name);
            if relative.as_os_str().is_empty()
                || !relative
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
            {
                return Err("invalid submodule index path".into());
            }
            let module = tree.join(relative);
            if let Some(admin) = submodule_admin(&module).await? {
                pending.push((module, admin));
            }
        }
        if pending.is_empty() {
            continue;
        }

        let admin = inspect(git, &tree, &["rev-parse", "--absolute-git-dir"], cancel).await?;
        let admin = canonical(Path::new(line(&admin)?))?;
        for (module, module_admin) in pending.drain(..) {
            if module_admin != module.join(".git")
                && !module_admin.starts_with(admin.join("modules"))
            {
                return Err("submodule Git directory escapes its parent repository".into());
            }
            if !seen.insert(module.clone()) {
                continue;
            }
            if seen.len() > 4096 {
                return Err("too many populated submodules to inspect safely".into());
            }
            if !super::parse::missing(&module_admin.join("commondir"))? {
                return Err("submodule redirects its common Git directory".into());
            }
            let top = inspect(git, &module, &["rev-parse", "--show-toplevel"], cancel).await?;
            if canonical(Path::new(line(&top)?))? != module {
                return Err("submodule redirects its worktree".into());
            }
            let actual =
                inspect(git, &module, &["rev-parse", "--absolute-git-dir"], cancel).await?;
            if canonical(Path::new(line(&actual)?))? != module_admin {
                return Err("submodule Git directory changed".into());
            }
            check_config_inner(git, &module, true, cancel).await?;
            queue.push(module);
        }
    }
    Ok(())
}

async fn submodule_admin(module: &Path) -> Result<Option<std::path::PathBuf>, String> {
    use super::parse::{canonical, line};

    let dot_git = module.join(".git");
    let metadata = match tokio::fs::symlink_metadata(&dot_git).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("inspect submodule Git directory: {error}")),
    };
    if canonical(module)? != module || canonical(&dot_git)? != dot_git {
        return Err("submodule checkout is linked or redirected".into());
    }
    if metadata.is_dir() {
        return Ok(Some(dot_git));
    }
    if !metadata.is_file() || metadata.len() > 8192 {
        return Err("invalid submodule Git file".into());
    }
    let gitfile = tokio::fs::read(dot_git)
        .await
        .map_err(|error| format!("read submodule Git file: {error}"))?;
    let target = line(&gitfile)?
        .strip_prefix("gitdir: ")
        .ok_or("invalid submodule Git file")?;
    let admin = canonical(&module.join(target))?;
    if !tokio::fs::symlink_metadata(&admin)
        .await
        .map_err(|error| format!("inspect submodule Git directory: {error}"))?
        .is_dir()
    {
        return Err("invalid submodule Git directory".into());
    }
    Ok(Some(admin))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelSource;

    #[tokio::test]
    async fn worktree_rejects_core_worktree_redirection() {
        let repo = super::super::rescue::tests::fixture();
        std::fs::create_dir(repo.path.join("redirected")).unwrap();
        repo.git(&["config", "core.worktree", "../redirected"]);
        let (_source, cancel) = CancelSource::new();
        let error = check_config(&Git, &repo.path, &cancel).await.unwrap_err();
        assert!(error.contains("redirects"), "{error}");
    }

    #[tokio::test]
    async fn worktree_rejects_external_content_filters() {
        let (_source, cancel) = CancelSource::new();
        for key in [
            "filter.custom.clean",
            "filter.custom.smudge",
            "filter.custom.process",
        ] {
            let repo = super::super::rescue::tests::fixture();
            repo.git(&["config", key, "cat"]);
            let error = check_config(&Git, &repo.path, &cancel).await.unwrap_err();
            assert!(error.contains("external content filter"), "{key}: {error}");
        }
    }

    #[test]
    fn worktree_command_clears_inherited_git_env_and_scopes_index() {
        let cwd = std::env::temp_dir();
        let plain = command(&cwd, None).expect("git in PATH");
        let envs: Vec<_> = plain
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let expected_null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        assert!(
            envs.iter()
                .any(|(k, v)| k == "GIT_CONFIG_NOSYSTEM" && v.as_deref() == Some("1"))
        );
        assert!(
            envs.iter()
                .any(|(k, v)| k == "GIT_CONFIG_GLOBAL" && v.as_deref() == Some(expected_null))
        );
        assert!(envs.iter().all(|(k, _)| {
            !matches!(k.as_str(), "GIT_DIR" | "GIT_WORK_TREE" | "GIT_INDEX_FILE")
        }));

        let temp_index = cwd.join("arbitrate-test-index");
        let scoped = command(&cwd, Some(&temp_index)).expect("git with scoped index");
        assert!(
            scoped
                .as_std()
                .get_envs()
                .any(|(k, v)| { k == "GIT_INDEX_FILE" && v == Some(temp_index.as_os_str()) })
        );
        assert!(command(&cwd, Some(Path::new("relative-index"))).is_err());
    }

    #[tokio::test]
    async fn worktree_prepare_cancellation_leaves_ref_and_releases_lock() {
        let repo = super::super::rescue::tests::fixture();
        let oid = repo.git(&["rev-parse", "HEAD"]);
        repo.git(&["update-ref", "refs/heads/temporary", &oid]);
        let (source, cancel) = CancelSource::new();
        let transaction = Git
            .prepare(
                &repo.path,
                &format!("delete refs/heads/temporary {oid}"),
                &cancel,
            )
            .await
            .expect("transaction prepares");
        source.cancel();
        assert!(transaction.finish(true, &cancel).await.is_err());
        assert_eq!(repo.git(&["rev-parse", "temporary"]), oid);
        repo.git(&["update-ref", "-d", "refs/heads/temporary", &oid]);
    }
}
