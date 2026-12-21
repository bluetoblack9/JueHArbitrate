//! Bounded, non-interactive review preflight. All arguments are passed directly.
use arbitrate_tools::cancel::CancelSignal;
use arbitrate_tui::{
    menu::Choice,
    review::{MAX_DIFF_BYTES, Outcome, Request, Target, branch_context},
};
use std::{
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{io::AsyncReadExt, process::Command};

pub(super) struct Commands<'a> {
    cwd: &'a Path,
    cancel: CancelSignal,
    git_env: Vec<(String, String)>,
    gh: &'a Path,
}
impl<'a> Commands<'a> {
    pub(super) fn new(cwd: &'a Path, cancel: CancelSignal) -> Self {
        Self {
            cwd,
            cancel,
            git_env: vec![],
            gh: Path::new("gh"),
        }
    }
    async fn git(&self, args: &[&str], budget: Duration) -> Result<String, String> {
        if budget.is_zero() {
            return Err("git timed out".into());
        }
        let mut cmd = Command::new("git");
        cmd.current_dir(self.cwd)
            .envs(self.git_env.iter().map(|(k, v)| (k, v)))
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args)
            .kill_on_drop(true)
            .stdin(Stdio::null());
        tokio::select! {
            biased;
            _=self.cancel.cancelled()=>Err("review cancelled".into()),
            _=tokio::time::sleep(budget)=>Err("git timed out".into()),
            result=cmd.output()=>{
                let out=result.map_err(|e|e.to_string())?;
                if !out.status.success(){return Err(String::from_utf8_lossy(&out.stderr).trim().into())}
                Ok(String::from_utf8_lossy(&out.stdout).trim_end().into())
            }
        }
    }
    // git starts the patch with a non-whitespace header. Retain at most
    // the inline budget, ignoring trailing Unicode whitespace even across reads.
    async fn patch(&self, range: &str, budget: Duration) -> Result<(String, bool), String> {
        let read = async {
            let mut child = Command::new("git")
                .current_dir(self.cwd)
                .envs(self.git_env.iter().map(|(k, v)| (k, v)))
                .env("GIT_TERMINAL_PROMPT", "0")
                .args(["diff", "--no-ext-diff", range, "--"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| e.to_string())?;
            let mut stdout = child.stdout.take().ok_or("git stdout unavailable")?;
            let mut bytes = Vec::with_capacity(MAX_DIFF_BYTES + 3);
            let mut tail = Vec::with_capacity(4);
            let mut overflow = false;
            let mut buf = [0; 8192];
            loop {
                let n = stdout.read(&mut buf).await.map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                let mut slice = &buf[..n];
                if !overflow {
                    let room = MAX_DIFF_BYTES.saturating_sub(bytes.len());
                    let take = slice.len().min(room);
                    bytes.extend_from_slice(&slice[..take]);
                    slice = &slice[take..];
                    if bytes.len() >= MAX_DIFF_BYTES {
                        // Finish at most 3 UTF-8 continuation bytes straddling MAX_DIFF_BYTES
                        // so overflow scanning begins on a scalar boundary without dropping data.
                        let cont = slice
                            .iter()
                            .take(3.min((MAX_DIFF_BYTES + 3).saturating_sub(bytes.len())))
                            .take_while(|&&b| (b & 0xC0) == 0x80)
                            .count();
                        bytes.extend_from_slice(&slice[..cont]);
                        slice = &slice[cont..];
                        if !slice.is_empty() || bytes.len() == MAX_DIFF_BYTES + 3 {
                            overflow = true;
                        }
                    }
                }
                if !slice.is_empty() {
                    overflow = true;
                    if overflow_has_non_whitespace(&mut tail, slice) {
                        let _ = child.kill().await;
                        return Ok((String::from_utf8_lossy(&bytes).into_owned(), true));
                    }
                }
            }
            if !child.wait().await.map_err(|e| e.to_string())?.success() {
                return Err("git diff failed".into());
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let truncated = !tail.is_empty() || text.trim().len() > MAX_DIFF_BYTES;
            Ok((text, truncated))
        };
        tokio::select! {
            biased;
            _=self.cancel.cancelled()=>Err("review cancelled".into()),
            _=tokio::time::sleep(budget)=>Err("git timed out".into()),
            result=read=>result,
        }
    }
    async fn authenticated(&self) -> bool {
        let mut cmd = Command::new(self.gh);
        cmd.current_dir(self.cwd)
            .args(["auth", "status"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .env("GH_PROMPT_DISABLED", "1")
            .kill_on_drop(true);
        tokio::select! {
            biased;
            _=self.cancel.cancelled()=>false,
            status=tokio::time::timeout(Duration::from_secs(5),cmd.status())=>matches!(status,Ok(Ok(s)) if s.success()),
        }
    }
    pub(super) async fn review(&self, request: Request) -> Result<Outcome, String> {
        let choose = matches!(request.target, Target::Choose);
        let query = Duration::from_secs(if choose { 2 } else { 5 });
        let deadline = Instant::now() + query;
        let rem = || deadline.saturating_duration_since(Instant::now());
        let diff = Duration::from_secs(10);
        let current = self.git(&["branch", "--show-current"], rem()).await;
        let mut scope = String::from("Review the current working directory.");
        let mut context = String::new();
        match current {
            Ok(current) => match &request.target {
                Target::Choose => {
                    let status = self.git(&["status", "--porcelain"], rem()).await?;
                    let names = self
                        .git(&["branch", "--format=%(refname:short)"], rem())
                        .await?;
                    let mut branches: Vec<_> = names
                        .lines()
                        .filter(|n| !n.is_empty() && *n != current)
                        .collect();
                    branches.sort_unstable();
                    let mut choices = Vec::new();
                    if !status.is_empty() {
                        choices.push(Choice {
                            id: "working-tree".into(),
                            description: "Current changes".into(),
                        })
                    }
                    choices.extend(branches.into_iter().map(|n| Choice {
                        id: format!("branch:{n}"),
                        description: format!("Compare against {n}"),
                    }));
                    choices.push(Choice {
                        id: "type-branch".into(),
                        description: "Type a branch name".into(),
                    });
                    return Ok(Outcome::Choices(choices));
                }
                Target::Branch(name) if name != &current => {
                    Target::branch(name)?;
                    let range = format!("{name}...HEAD");
                    let (body, truncated) = self
                        .patch(&range, diff)
                        .await
                        .map_err(|e| format!("review {name}: {e}"))?;
                    let stat = self.git(&["diff", "--stat", &range, "--"], diff).await?;
                    scope = format!("Review the git diff between the current branch and {name}.");
                    context = branch_context(name, &stat, &body, truncated)
                        .ok_or_else(|| format!("no diff against {name}"))?;
                }
                _ => {
                    let changes = self.git(&["status", "--porcelain"], diff).await?;
                    if !changes.is_empty() {
                        let mut stat = match self.git(&["diff", "--stat", "HEAD", "--"], diff).await
                        {
                            Ok(stat) => stat,
                            Err(e) if e == "review cancelled" || e == "git timed out" => {
                                return Err(e);
                            }
                            Err(_) => String::new(),
                        };
                        if stat.is_empty() {
                            stat = self
                                .git(&["diff", "--cached", "--stat", "--"], diff)
                                .await?
                        }
                        scope = "Review the current git working-tree changes.".into();
                        context = format!("Changed files:\n{changes}\n{stat}");
                    }
                }
            },
            Err(err) => {
                if self.cancel.is_cancelled() || err == "review cancelled" {
                    return Err("review cancelled".into());
                }
                if err.contains("timed out") {
                    return Err("git timed out".into());
                }
                if let Target::Branch(name) = &request.target {
                    return Err(format!(
                        "no diff found between current branch and {name} ({err})"
                    ));
                }
            }
        }
        let ready = request.comment && self.authenticated().await;
        if self.cancel.is_cancelled() {
            return Err("review cancelled".into());
        }
        Ok(Outcome::Prompt {
            text: request.prompt(&scope, &context, ready),
            notice: (request.comment && !ready)
                .then(|| "gh unavailable or not authenticated, reporting in chat".into()),
        })
    }
}
#[cfg(test)]
mod tests;

/// Stream-scan overflow bytes past `MAX_DIFF_BYTES` for any non-whitespace Unicode scalar
/// or invalid UTF-8 byte (which renders as U+FFFD, non-whitespace), carrying incomplete
/// multi-byte sequences across chunk boundaries.
fn overflow_has_non_whitespace(tail: &mut Vec<u8>, mut chunk: &[u8]) -> bool {
    while !chunk.is_empty() {
        if !tail.is_empty() {
            let need = 4usize.saturating_sub(tail.len()).min(chunk.len());
            tail.extend_from_slice(&chunk[..need]);
            chunk = &chunk[need..];
            match std::str::from_utf8(tail) {
                Ok(valid) => {
                    let has_non_ws = valid.chars().any(|c| !c.is_whitespace());
                    tail.clear();
                    if has_non_ws {
                        return true;
                    }
                }
                Err(err) => {
                    let up_to = err.valid_up_to();
                    if up_to > 0 {
                        let valid = std::str::from_utf8(&tail[..up_to]).unwrap();
                        if valid.chars().any(|c| !c.is_whitespace()) {
                            return true;
                        }
                        tail.drain(..up_to);
                    }
                    if err.error_len().is_some() {
                        // Invalid UTF-8 byte -> U+FFFD (non-whitespace).
                        return true;
                    }
                }
            }
            continue;
        }
        match std::str::from_utf8(chunk) {
            Ok(valid) => return valid.chars().any(|c| !c.is_whitespace()),
            Err(err) => {
                let up_to = err.valid_up_to();
                if up_to > 0 {
                    let valid = std::str::from_utf8(&chunk[..up_to]).unwrap();
                    if valid.chars().any(|c| !c.is_whitespace()) {
                        return true;
                    }
                }
                if err.error_len().is_some() {
                    return true;
                }
                tail.extend_from_slice(&chunk[up_to..]);
                return false;
            }
        }
    }
    false
}
