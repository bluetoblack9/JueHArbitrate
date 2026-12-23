use super::*;

const HOUR: i64 = 3_600_000_000_000;
const DISCARDED: &str = "refs/arbitrate/discarded/";
const OWNED: &str = "refs/arbitrate/worktrees/";

impl Manager {
    pub async fn startup_gc(&self, c: &CancelSignal) -> Vec<String> {
        let mut errors = Vec::new();
        if let Err(e) = self.prune_discarded(48 * HOUR, c).await {
            if e.starts_with("Git executable was not found")
                || e.contains("not a git repository")
                || (e.contains("start:")
                    && (e.contains("os error 2)") || e.contains("program not found")))
            {
                return errors;
            }
            errors.push(format!("worktree: prune discarded: {e}"));
        }
        if !c.is_cancelled()
            && let Err(e) = self.prune_orphans(168 * HOUR, c).await
        {
            errors.push(format!("worktree: prune orphans: {e}"));
        }
        errors.extend(self.take_warnings());
        errors
    }
    fn cutoff(&self, age_ns: i64) -> Res<i128> {
        Ok((self.now)()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(err)?
            .as_nanos() as i128
            - i128::from(age_ns))
    }
    pub async fn prune_discarded(&self, age_ns: i64, c: &CancelSignal) -> Res<usize> {
        let cutoff = self.cutoff(age_ns)?;
        let refs = self.refs(DISCARDED, c).await?;
        let mut candidates = refs
            .into_iter()
            .filter(|(name, _)| {
                name.strip_prefix(DISCARDED)
                    .and_then(|id| timestamp(id, 16))
                    .is_some_and(|t| i128::from(t) * 1_000_000_000 <= cutoff)
            })
            .peekable();
        if candidates.peek().is_none() {
            return Ok(0);
        }
        let common = self.common(&self.project, c).await?;
        let Some(_lease) = self.rescue_lock(&common, false).await? else {
            return Ok(0);
        };
        let mut count = 0;
        for (r, object) in candidates {
            check(c, None)?;
            match self.reference(&r, c).await {
                Ok(Some(current)) if current == object => {}
                Ok(_) => continue,
                Err(e) if c.is_cancelled() => return Err(e),
                Err(e) => {
                    self.warn(format!("worktree gc: skip {r}: {e}"));
                    continue;
                }
            }
            match self.remove_ref(&r, &object, c).await {
                Ok(()) => count += 1,
                Err(e) => self.warn(format!("worktree gc: skip {r}: {e}")),
            }
        }
        check(c, None)?;
        Ok(count)
    }
    pub async fn prune_orphans(&self, age_ns: i64, c: &CancelSignal) -> Res<usize> {
        if age_ns <= 0 {
            return Ok(0);
        }
        let cutoff = self.cutoff(age_ns)?;
        let refs = self.refs(OWNED, c).await?;
        let mut count = 0;
        for (r, base) in refs {
            check(c, None)?;
            let Some(id) = r.strip_prefix(OWNED) else {
                continue;
            };
            let Some(time) = timestamp(id, 6) else {
                self.warn(format!("worktree gc: skip malformed {r}"));
                continue;
            };
            if i128::from(time) * 1_000_000_000 > cutoff
                || self.active.lock().unwrap().contains_key(id)
            {
                continue;
            }
            match self.collect_one(id, &base, c).await {
                Ok(true) => count += 1,
                Ok(false) => {}
                Err(e) => self.warn(format!("worktree gc: skip {r}: {e}")),
            }
        }
        check(c, None)?;
        Ok(count)
    }
    async fn merged(&self, object: &str, c: &CancelSignal) -> Res<()> {
        self.run(
            &self.project,
            &["merge-base", "--is-ancestor", object, "HEAD"],
            c,
        )
        .await
        .map_err(|e| format!("unmerged commits or unknown ancestry: {e}"))?;
        Ok(())
    }
    async fn collect_one(&self, id: &str, base: &str, c: &CancelSignal) -> Res<bool> {
        if parse::missing(&self.meta().join(format!("{id}.json")))? {
            return Ok(false);
        }
        let Some(lease) = self.acquire(id, false).await? else {
            return Ok(false);
        };
        let reader = Arc::clone(&lease);
        let record = blocking(move || reader.load()).await?;
        let common = self.common(&self.project, c).await?;
        self.validate_record(&record, &common)?;
        if !record.pinned
            || base != record.base
            || self.reference(&pin(id), c).await?.as_deref() != Some(base)
        {
            return Err("worktree pin changed".into());
        }
        let path = self.root.join(id);
        if canonical(&path)? != path || path == self.project {
            return Err("unsafe checkout path".into());
        }
        let missing = parse::missing(&path)?;
        let rows = self.entries(c).await?;
        let row = rows.iter().find(|e| e.path == path);
        if record.exiting {
            if !missing || row.is_some() {
                return Err("explicit cleanup incomplete; manual review required".into());
            }
            self.finish_record(&lease, &record, c, None).await?;
            return Ok(true);
        }
        self.merged(base, c).await?;
        let branch = format!("refs/heads/{}", record.branch);
        let tip = self.reference(&branch, c).await?;
        if let Some(tip) = &tip {
            self.merged(tip, c).await?;
        }
        if rows
            .iter()
            .any(|e| e.path != path && e.branch == record.branch)
        {
            return Err("branch in use by another checkout".into());
        }
        if let Some(e) = row {
            if e.locked || e.branch != record.branch || tip.as_ref() != Some(&e.head) {
                return Err("worktree locked or HEAD changed".into());
            }
            self.merged(&e.head, c).await?;
        }
        if missing {
            if row.is_some() {
                let wt = path.clone();
                let common = common.clone();
                let signal = c.clone();
                blocking(move || remove_stale(&common, &wt, &signal).map_err(io::Error::other))
                    .await?;
            }
        } else {
            let current = self.registered(&path, &record, c).await?;
            if Some(&current) != row || self.status(&path, c).await? != 0 {
                return Err("dirty or changed worktree".into());
            }
            rescue::check_tree(self.git.as_ref(), &path, c).await?;
            if self.registered(&path, &record, c).await? != current {
                return Err("checkout changed".into());
            }
            self.run(
                &self.project,
                &["worktree", "remove", parse::text(&path)?],
                c,
            )
            .await?;
        }
        if record.automatic
            && let Some(tip) = tip
        {
            let tx = self
                .git
                .prepare(&self.project, &format!("delete {branch} {tip}"), c)
                .await?;
            let verify = async {
                let rows = self.entries(c).await?;
                if rows.is_empty()
                    || rows
                        .iter()
                        .any(|e| e.branch == record.branch || e.path == path)
                {
                    return Err("branch in use after prepare".to_owned());
                }
                self.merged(&tip, c).await?;
                check(c, None)
            }
            .await;
            tx.finish(verify.is_ok(), c).await?;
            verify?;
        }
        self.finish_record(&lease, &record, c, None).await?;
        Ok(true)
    }
}

/// Do not run repository-wide prune. Only the backlink identifies a stale admin entry.
pub(super) fn remove_stale(common: &Path, path: &Path, c: &CancelSignal) -> Res<()> {
    let dir = common.join("worktrees");
    if canonical(&dir)? != dir {
        return Err("unsafe Git worktrees directory".into());
    }
    let mut found = None;
    for item in fs::read_dir(&dir).map_err(err)? {
        let Ok(item) = item else {
            continue;
        };
        let Ok(kind) = item.file_type() else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        let admin = item.path();
        let Ok(points) = cleanup::admin_points_to(&admin, path) else {
            continue;
        };
        if points && found.replace(admin).is_some() {
            return Err("ambiguous gitdir backlink".into());
        }
    }
    let admin = found.ok_or("missing gitdir backlink")?;
    if !parse::missing(&admin.join("locked"))?
        || !parse::missing(path)?
        || !cleanup::admin_points_to(&admin, path)?
    {
        return Err("worktree state changed".into());
    }
    check(c, None)?;
    fs::remove_dir_all(admin).map_err(err)
}
