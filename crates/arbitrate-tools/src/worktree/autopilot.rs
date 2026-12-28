use super::*;
use crate::cancel::CancelSource;

#[derive(Debug, Default)]
pub struct CommitEvidence {
    pub sha: String,
    pub files: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub diagnostic: Option<String>,
}

/// Checks for a Git working directory with a commit usable as a worktree base.
pub async fn is_git_worktree(cwd: &Path, cancel: &CancelSignal) -> bool {
    let args = ["rev-parse", "--is-inside-work-tree"].map(OsString::from);
    if !Git
        .run(cwd, &args, None, b"", cancel)
        .await
        .is_ok_and(|output| output.status.success() && line(&output.stdout) == Ok("true"))
    {
        return false;
    }
    let args = ["rev-parse", "--verify", "--end-of-options", "HEAD^{commit}"].map(OsString::from);
    Git.run(cwd, &args, None, b"", cancel)
        .await
        .is_ok_and(|output| output.status.success() && oid(&output.stdout).is_ok())
}

impl Manager {
    pub(crate) fn release_isolation(&self, tree: &Worktree, owner: &Arc<()>) -> Res<()> {
        let mut active = self.active.lock().unwrap();
        let entry = active
            .get(&tree.id)
            .ok_or("isolated worktree ownership changed")?;
        if !entry
            .isolation
            .as_ref()
            .is_some_and(|held| Arc::ptr_eq(held, owner))
        {
            return Err("isolated worktree ownership changed".into());
        }
        active.remove(&tree.id);
        Ok(())
    }

    pub(crate) async fn commit_isolation(
        &self,
        tree: &Worktree,
        owner: &Arc<()>,
        title: &str,
        cancel: &CancelSignal,
    ) -> Res<CommitEvidence> {
        if cancel.is_cancelled() {
            return Ok(CommitEvidence::default());
        }
        let entry = self
            .active
            .lock()
            .unwrap()
            .get(&tree.id)
            .cloned()
            .filter(|entry| {
                entry
                    .isolation
                    .as_ref()
                    .is_some_and(|held| Arc::ptr_eq(held, owner))
            })
            .ok_or("isolated worktree ownership changed")?;
        let _busy = entry.busy.try_lock().map_err(|_| "worktree is busy")?;
        let lease = entry.lease.clone();
        let record = blocking(move || lease.load()).await?;
        let path = &tree.path;
        let common = self.common(&self.project, cancel).await?;
        self.validate_record(&record, &common)?;
        let before = self.registered(path, &record, cancel).await?;
        git::check_config(self.git.as_ref(), path, cancel).await?;
        git::check_submodule_config(self.git.as_ref(), path, cancel).await?;
        self.check_autopilot_commit_state(path, cancel).await?;
        self.run(path, &["add", "-A"], cancel).await?;
        let diff = [
            "diff",
            "--cached",
            "--quiet",
            "--no-ext-diff",
            "--no-textconv",
        ]
        .map(OsString::from);
        let staged = self.git.run(path, &diff, None, b"", cancel).await?;
        match staged.status.code() {
            Some(0) => return Ok(CommitEvidence::default()),
            Some(1) => {}
            _ => {
                return Err(format!(
                    "git diff --cached: {}",
                    String::from_utf8_lossy(&staged.stderr).trim()
                ));
            }
        }
        if cancel.is_cancelled() {
            return Ok(CommitEvidence::default());
        }
        if self.registered(path, &record, cancel).await? != before {
            return Err("checkout changed before automatic commit".into());
        }
        git::check_config(self.git.as_ref(), path, cancel).await?;
        self.check_autopilot_commit_state(path, cancel).await?;
        if cancel.is_cancelled() {
            return Ok(CommitEvidence::default());
        }

        // After commit admission, await Git and verify the ref even if the run is cancelled.
        let (_source, settle) = CancelSource::new();
        let message = format!("autopilot: {title}");
        let committed = self
            .run(
                path,
                &["commit", "-q", "--cleanup=verbatim", "-m", &message],
                &settle,
            )
            .await;
        let after = self.registered(path, &record, &settle).await?;
        if after.head == before.head {
            return committed.and(Err("Git did not advance the worktree branch".into()));
        }
        let commit = self
            .run(path, &["cat-file", "commit", &after.head], &settle)
            .await?;
        let mut parents = commit
            .split(|byte| *byte == b'\n')
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.strip_prefix(b"parent "));
        if parents.next() != Some(before.head.as_bytes()) || parents.next().is_some() {
            return Err(
                "worktree branch advanced to a commit without the expected single parent".into(),
            );
        }
        if committed.is_err() {
            let subject = self
                .run(
                    path,
                    &["show", "--no-patch", "--format=%B", &after.head, "--"],
                    &settle,
                )
                .await?;
            if String::from_utf8_lossy(&subject).trim_end() != message.trim_end() {
                return committed.and(Err(
                    "worktree branch advanced to an unexpected commit".into()
                ));
            }
        }
        let sha = self
            .run(path, &["rev-parse", "--short", "HEAD"], &settle)
            .await?;
        let sha = line(&sha)?;
        if !after.head.starts_with(sha) {
            return Err("checkout HEAD changed during automatic commit verification".into());
        }
        let mut evidence = CommitEvidence {
            sha: sha.to_owned(),
            diagnostic: committed.err(),
            ..Default::default()
        };
        match self
            .run(
                path,
                &[
                    "show",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--find-renames",
                    "--numstat",
                    "--format=",
                    &after.head,
                    "--",
                ],
                &settle,
            )
            .await
        {
            Ok(output) => read_numstat(&output, &mut evidence),
            Err(error) => {
                evidence.diagnostic = Some(match evidence.diagnostic {
                    Some(prior) => format!("{prior}; {error}"),
                    None => error,
                });
            }
        }
        Ok(evidence)
    }

    async fn check_autopilot_commit_state(&self, path: &Path, cancel: &CancelSignal) -> Res<()> {
        let unmerged = self
            .run(path, &["ls-files", "--unmerged", "-z"], cancel)
            .await?;
        if !unmerged.is_empty() {
            return Err("automatic commit skipped: Git index has unmerged entries".into());
        }
        let git_dir = self
            .run(path, &["rev-parse", "--absolute-git-dir"], cancel)
            .await?;
        let git_dir = Path::new(line(&git_dir)?);
        for marker in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "REBASE_HEAD",
            "rebase-merge",
            "rebase-apply",
            "sequencer",
        ] {
            if !parse::missing(&git_dir.join(marker))? {
                return Err(format!(
                    "automatic commit skipped: Git operation in progress ({marker})"
                ));
            }
        }
        Ok(())
    }
}

fn read_numstat(output: &[u8], evidence: &mut CommitEvidence) {
    for row in output.split(|byte| *byte == b'\n') {
        let mut fields = row.splitn(3, |byte| *byte == b'\t');
        if let (Some(ins), Some(del), Some(_)) = (fields.next(), fields.next(), fields.next()) {
            evidence.files += 1;
            evidence.insertions = evidence.insertions.saturating_add(num_or_zero(ins));
            evidence.deletions = evidence.deletions.saturating_add(num_or_zero(del));
        }
    }
}

fn num_or_zero(bytes: &[u8]) -> usize {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|field| field.parse().ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numstat_counts_binary_and_renames_and_ignores_bad_numbers() {
        let mut evidence = CommitEvidence::default();
        read_numstat(
            b"2\t1\tnew\r\n-\t-\tbinary\n0\t0\tfrom => to\n-8\tx\tnumeric\nmalformed\tline\n",
            &mut evidence,
        );
        assert_eq!(
            (evidence.files, evidence.insertions, evidence.deletions),
            (4, 2, 1)
        );
    }
}
