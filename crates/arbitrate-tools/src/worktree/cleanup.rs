use super::*;

impl Manager {
    pub async fn status(&self, path: &Path, c: &CancelSignal) -> Res<usize> {
        git::check_config(self.git.as_ref(), path, c).await?;
        git::check_submodule_config(self.git.as_ref(), path, c).await?;
        let out = self
            .run(
                path,
                &["status", "--porcelain=v1", "-z", "--untracked-files=normal"],
                c,
            )
            .await?;
        parse::changes(&out)
    }
    pub async fn cleanup(&self, path: &Path, if_dirty: &str, c: &CancelSignal) -> Res<Cleanup> {
        self.cleanup_inner(path, if_dirty, c, None, None).await
    }
    pub(crate) async fn cleanup_authorized(
        &self,
        path: &Path,
        if_dirty: &str,
        c: &CancelSignal,
        permit: &EffectPermit,
    ) -> Res<Cleanup> {
        self.cleanup_inner(path, if_dirty, c, Some(permit), None)
            .await
    }
    pub(crate) async fn settle_isolation(
        &self,
        path: &Path,
        owner: &Arc<()>,
        c: &CancelSignal,
    ) -> Res<Cleanup> {
        self.cleanup_inner(path, "keep", c, None, Some(owner)).await
    }
    pub(super) fn validate_record(&self, r: &Record, common: &Path) -> Res<()> {
        if self.project != r.project
            || common != r.common
            || r.branch.chars().any(char::is_control)
            || (if r.automatic {
                r.branch != auto(&r.id)
            } else {
                reserved_branch(&r.branch)
            })
        {
            return Err("worktree ownership mismatch".into());
        }
        Ok(())
    }
    pub(super) async fn registered(&self, path: &Path, r: &Record, c: &CancelSignal) -> Res<Entry> {
        if canonical(path)? != path
            || !fs::symlink_metadata(path).map_err(err)?.is_dir()
            || !fs::symlink_metadata(path.join(".git"))
                .map_err(err)?
                .is_file()
            || self.common(path, c).await? != r.common
        {
            return Err("worktree location or repository changed".into());
        }
        let rows = self.entries(c).await?;
        let mut matches = rows.into_iter().skip(1).filter(|e| e.path == path);
        let entry = matches.next().ok_or("worktree is not registered")?;
        if matches.next().is_some() || entry.branch != r.branch || entry.locked || entry.prunable {
            return Err("worktree is locked, stale or has changed branch".into());
        }
        // A linked checkout must point back to the precise administrative directory.
        let gd = self
            .run(path, &["rev-parse", "--absolute-git-dir"], c)
            .await?;
        let admin = canonical(Path::new(line(&gd)?))?;
        if admin.parent() != Some(&r.common.join("worktrees")) || !admin_points_to(&admin, path)? {
            return Err("worktree administration path mismatch".into());
        }
        Ok(entry)
    }
    async fn cleanup_inner(
        &self,
        path: &Path,
        if_dirty: &str,
        c: &CancelSignal,
        permit: Option<&EffectPermit>,
        isolation: Option<&Arc<()>>,
    ) -> Res<Cleanup> {
        check(c, permit)?;
        if !matches!(if_dirty, "" | "keep" | "discard") {
            return Err("if_dirty must be keep|discard".into());
        }
        if !path.is_absolute()
            || path
                .components()
                .any(|p| p == std::path::Component::ParentDir)
        {
            return Err("expected absolute managed worktree path".into());
        }
        let id = path
            .file_name()
            .and_then(|f| f.to_str())
            .filter(|s| timestamp(s, 6).is_some())
            .ok_or("invalid worktree ID")?
            .to_owned();
        if canonical(path.parent().ok_or("missing parent")?)? != self.root
            || !fs::symlink_metadata(path).map_err(err)?.is_dir()
        {
            return Err("not a managed worktree".into());
        }
        let path = self.root.join(&id);
        if canonical(&path)? != path || path == self.project {
            return Err("unsafe checkout path".into());
        }
        let owner = self.active.lock().unwrap().get(&id).cloned();
        match (
            owner.as_ref().and_then(|active| active.isolation.as_ref()),
            isolation,
        ) {
            (Some(held), Some(presented)) if Arc::ptr_eq(held, presented) => {}
            (Some(_), _) => return Err("worktree is busy (owned by an active agent task)".into()),
            (None, Some(_)) => return Err("isolated worktree ownership changed".into()),
            (None, None) => {}
        }
        let _busy = owner
            .as_ref()
            .map(|a| a.busy.try_lock())
            .transpose()
            .map_err(|_| "worktree is busy")?;
        let other;
        let lease = if let Some(a) = &owner {
            &a.lease
        } else {
            if parse::missing(&self.meta().join(format!("{id}.json")))? {
                return Err("missing worktree ownership record".into());
            }
            check(c, permit)?;
            other = self
                .acquire(&id, false)
                .await?
                .ok_or("worktree owned by another session")?;
            &other
        };
        let reader = Arc::clone(lease);
        let mut record = blocking(move || reader.load()).await?;
        let common = self.common(&self.project, c).await?;
        self.validate_record(&record, &common)?;
        let before = self.registered(&path, &record, c).await?;
        if record.pinned
            && self.reference(&pin(&id), c).await?.as_deref() != Some(record.base.as_str())
        {
            return Err("worktree pin changed".into());
        }
        let changes = self.status(&path, c).await?;
        if changes > 0 && if_dirty != "discard" {
            self.active.lock().unwrap().remove(&id);
            return Ok(Cleanup::Kept {
                path,
                branch: record.branch,
                changes,
            });
        }

        rescue::check_tree(self.git.as_ref(), &path, c).await?;
        check(c, permit)?;
        let mut rescue = None;
        let mut transaction = None;
        let _lock;
        if changes > 0 {
            let object = rescue::snapshot(self.git.as_ref(), &path, &self.meta(), c).await?;
            check(c, permit)?;
            _lock = self.wait_for_rescue(&common, c).await?;
            let name = self.publish(&object, c, permit).await?;
            // A second state root may point at the same repository. Protect the rescue
            // ref itself as well as the shared state lock while discarding files.
            transaction = Some(
                self.git
                    .prepare(&self.project, &format!("verify {name} {object}"), c)
                    .await?,
            );
            rescue = Some((name, object));
        }
        let result = async {
            if self.registered(&path, &record, c).await? != before {
                return Err("worktree changed during cleanup".into());
            }
            let mut paths = Vec::new();
            if let Some((name, object)) = &rescue {
                if self.reference(name, c).await?.as_ref() != Some(object) {
                    return Err("rescue reference changed".into());
                }
                paths = self
                    .run(
                        &path,
                        &["ls-files", "--others", "--exclude-standard", "-z"],
                        c,
                    )
                    .await?;
                rescue::verify(self.git.as_ref(), &path, &self.meta(), object, c).await?;
            }
            let rescued = std::str::from_utf8(&paths).map_err(err)?;
            check(c, permit)?;
            record.exiting = true;
            // Atomic publication can fsync and retry a rename on Windows.
            // Keep the same lease alive through the blocking operation.
            let writer = Arc::clone(lease);
            let intent = record.clone();
            blocking(move || writer.save(&intent)).await?;
            if rescue.is_some() {
                check(c, permit)?;
                // Restore only the index and files. Never move a concurrently updated branch.
                self.run(&path, &["read-tree", "--reset", "-u", &before.head], c)
                    .await?;
                // Never sweep late arrivals with a blanket clean. Git receives literal
                // names only, and a final dirty check vetoes removal if anything remains.
                for file in rescued.split_terminator('\0') {
                    check(c, permit)?;
                    if !fs::symlink_metadata(path.join(file)).map_err(err)?.is_dir() {
                        self.run(&path, &["clean", "-f", "--", file], c).await?;
                    }
                }
            }
            if self.status(&path, c).await? != 0
                || self.registered(&path, &record, c).await? != before
            {
                return Err("worktree changed before removal".into());
            }
            check(c, permit)?;
            self.run(
                &self.project,
                &["worktree", "remove", parse::text(&path)?],
                c,
            )
            .await?;
            Ok::<(), String>(())
        }
        .await;
        if let Some(tx) = transaction
            && let Err(e) = tx.finish(false, c).await
        {
            self.warn(e);
        }
        result.map_err(|e| match &rescue {
            Some((name, _)) => format!("{e}; rescue stash at {name}; inspect {}", path.display()),
            None => e,
        })?;
        self.active.lock().unwrap().remove(&id);
        if let Err(e) = self.finish_record(lease, &record, c, permit).await {
            self.warn(format!("worktree: finish {id}: {e}"));
        }
        Ok(match rescue {
            Some((rescue, _)) => Cleanup::Discarded { changes, rescue },
            None => Cleanup::Cleaned,
        })
    }
    pub(super) async fn finish_record(
        &self,
        lease: &Arc<Lease>,
        r: &Record,
        c: &CancelSignal,
        permit: Option<&EffectPermit>,
    ) -> Res<()> {
        check(c, permit)?;
        if r.pinned {
            self.remove_ref(&pin(&r.id), &r.base, c).await?;
        }
        let lease = Arc::clone(lease);
        blocking(move || lease.remove()).await
    }
    async fn wait_for_rescue(&self, common: &Path, c: &CancelSignal) -> Res<Lease> {
        for _ in 0..100 {
            check(c, None)?;
            if let Some(l) = self.rescue_lock(common, true).await? {
                return Ok(l);
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        Err("rescue lock busy".into())
    }
    async fn publish(
        &self,
        object: &str,
        c: &CancelSignal,
        permit: Option<&EffectPermit>,
    ) -> Res<String> {
        for _ in 0..8 {
            let name = format!("refs/arbitrate/discarded/{}", self.name(16)?);
            check(c, permit)?;
            match self.create_ref(&name, object, c).await {
                Ok(()) => return Ok(name),
                Err(e) if self.reference(&name, c).await?.is_none() => return Err(e),
                Err(_) => continue,
            }
        }
        Err("rescue id collision limit reached".into())
    }
}

pub(super) fn admin_points_to(admin: &Path, path: &Path) -> Res<bool> {
    let file = admin.join("gitdir");
    if !fs::symlink_metadata(&file).map_err(err)?.is_file() {
        return Ok(false);
    }
    let data = fs::read(file).map_err(err)?;
    let target = Path::new(line(&data)?);
    Ok(target.is_absolute() && canonical(target)? == path.join(".git"))
}
