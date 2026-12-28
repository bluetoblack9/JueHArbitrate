//! Git worktrees owned by the current Arbitrate project.
mod autopilot;
mod cleanup;
mod gc;
mod git;
mod parse;
mod rescue;
#[cfg(test)]
mod scenarios;

use crate::{cancel::CancelSignal, permission::EffectPermit};
use arbitrate_core::paths::{Paths, canonical_project_root};
use arbitrate_state::{
    atomic,
    worktree::{Lease, Record},
};
use git::{Git, GitRunner};
use parse::{Entry, canonical, line, oid, timestamp};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fmt::Display,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

pub use autopilot::{CommitEvidence, is_git_worktree};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub id: String,
    pub path: PathBuf,
    pub branch: String,
    pub base: String,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Cleanup {
    Cleaned,
    Kept {
        path: PathBuf,
        branch: String,
        changes: usize,
    },
    Discarded {
        changes: usize,
        rescue: String,
    },
}

struct Active {
    tree: Worktree,
    lease: Arc<Lease>,
    busy: tokio::sync::Mutex<()>,
    isolation: Option<Arc<()>>,
}

/// A single session owns the leases. Disk discovery deliberately ignores this cache.
pub struct Manager {
    project: PathBuf,
    root: PathBuf,
    home: PathBuf,
    active: Mutex<BTreeMap<String, Arc<Active>>>,
    // Git scans sibling registrations during add and list. A concurrent add
    // may expose its new admin directory before it has written commondir.
    registrations: tokio::sync::RwLock<()>,
    warnings: Mutex<Vec<String>>,
    git: Box<dyn GitRunner>,
    now: fn() -> SystemTime,
    random: fn() -> io::Result<[u8; 8]>,
    #[cfg(test)]
    on_create_saved: Option<Box<dyn Fn() + Send + Sync>>,
}

type Res<T> = Result<T, String>;
fn err(e: impl Display) -> String {
    e.to_string()
}
fn check(c: &CancelSignal, permit: Option<&EffectPermit>) -> Res<()> {
    if c.is_cancelled() {
        return Err("worktree operation cancelled".into());
    }
    if let Some(p) = permit {
        p.verify().map_err(err)?;
    }
    Ok(())
}
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> io::Result<T> + Send + 'static) -> Res<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(err)?
        .map_err(err)
}
fn pin(id: &str) -> String {
    format!("refs/arbitrate/worktrees/{id}")
}
fn auto(id: &str) -> String {
    format!("arbitrate/wt/{id}")
}
fn reserved(value: &str) -> bool {
    let s = value.to_ascii_lowercase();
    let s = s.strip_prefix("refs/heads/").unwrap_or(&s);
    matches!(s, "seek" | "seek/wt" | "arbitrate" | "arbitrate/wt")
        || ["seek/wt/", "arbitrate/wt/", "refs/seek/", "refs/arbitrate/"]
            .iter()
            .any(|p| s.starts_with(p))
}
pub(super) fn reserved_branch(branch: &str) -> bool {
    branch.starts_with('-')
        || branch.chars().any(char::is_control)
        || branch.starts_with("refs/")
        || branch.eq_ignore_ascii_case("head")
        || reserved(branch)
}

impl Manager {
    pub fn new(paths: &Paths, project: &Path) -> Res<Self> {
        let project = canonical_project_root(project).map_err(err)?;
        let home = canonical(paths.root())?;
        let root = canonical(&paths.project_worktrees(&project))?;
        if !root.starts_with(&home) {
            return Err("worktree root escapes state directory".into());
        }
        Ok(Self {
            project,
            root,
            home,
            active: Mutex::default(),
            registrations: tokio::sync::RwLock::default(),
            warnings: Mutex::default(),
            git: Box::new(Git),
            now: SystemTime::now,
            random: atomic::random_bytes_8,
            #[cfg(test)]
            on_create_saved: None,
        })
    }
    fn warn(&self, s: impl Into<String>) {
        self.warnings.lock().unwrap().push(s.into());
    }
    pub fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut *self.warnings.lock().unwrap())
    }
    fn meta(&self) -> PathBuf {
        self.root.join(".management")
    }
    fn name(&self, len: usize) -> Res<String> {
        let secs = (self.now)()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(err)?
            .as_secs();
        let stamp = atomic::format_compact_utc(secs as i64).map_err(err)?;
        let hex = format!("{:016x}", u64::from_be_bytes((self.random)().map_err(err)?));
        Ok(format!("{stamp}-{}", &hex[..len]))
    }
    async fn acquire(&self, id: &str, new: bool) -> Res<Option<Arc<Lease>>> {
        let dir = self.meta();
        let id = id.to_owned();
        blocking(move || {
            if canonical(&dir).map_err(io::Error::other)? != dir {
                return Err(io::Error::other("worktree lock path changed"));
            }
            Ok(Lease::acquire(&dir, &id, new)?.map(Arc::new))
        })
        .await
    }
    async fn rescue_lock(&self, common: &Path, shared: bool) -> Res<Option<Lease>> {
        let key = format!(
            "{:x}",
            Sha256::digest(common.as_os_str().as_encoded_bytes())
        );
        let dir = self.home.join("worktree-locks");
        blocking(move || Lease::rescue(&dir, &key, shared)).await
    }
    async fn run(&self, cwd: &Path, args: &[&str], c: &CancelSignal) -> Res<Vec<u8>> {
        let args: Vec<_> = args.iter().map(OsString::from).collect();
        let out = self.git.run(cwd, &args, None, &[], c).await?;
        if !out.status.success() {
            return Err(format!(
                "git {}: {}",
                args[0].to_string_lossy(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(out.stdout)
    }
    async fn common(&self, cwd: &Path, c: &CancelSignal) -> Res<PathBuf> {
        let bytes = self
            .run(
                cwd,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                c,
            )
            .await?;
        let path = PathBuf::from(line(&bytes)?);
        if !path.is_absolute() {
            return Err("invalid Git common directory".into());
        }
        canonical_project_root(&path).map_err(err)
    }
    async fn entries(&self, c: &CancelSignal) -> Res<Vec<Entry>> {
        let registration = tokio::select! {
            () = c.cancelled() => return Err("Git operation cancelled".into()),
            guard = self.registrations.read() => guard,
        };
        let out = self
            .run(&self.project, &["worktree", "list", "--porcelain", "-z"], c)
            .await?;
        drop(registration);
        blocking(move || parse::entries(&out).map_err(io::Error::other)).await
    }
    pub async fn list_from_disk(&self, c: &CancelSignal) -> Res<Vec<Worktree>> {
        let mut trees = Vec::new();
        for e in self.entries(c).await?.into_iter().skip(1) {
            if e.path.parent() != Some(&self.root) {
                continue;
            }
            let Some(id) = e.path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if timestamp(id, 6).is_none() {
                continue;
            }
            trees.push(Worktree {
                id: id.into(),
                path: e.path,
                branch: e.branch,
                base: e.head,
            });
        }
        trees.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(trees)
    }
    pub fn list(&self) -> Vec<Worktree> {
        self.active
            .lock()
            .unwrap()
            .values()
            .map(|a| a.tree.clone())
            .collect()
    }
    pub fn map_to_project(&self, path: &Path) -> PathBuf {
        if !path.is_absolute() {
            return path.to_owned();
        }
        let Ok(p) = canonical(path) else {
            return path.to_owned();
        };
        self.list()
            .into_iter()
            .filter_map(|t| {
                p.strip_prefix(&t.path)
                    .ok()
                    .map(|s| (t.path.components().count(), s))
            })
            .max_by_key(|x| x.0)
            .map(|(_, s)| self.project.join(s))
            .unwrap_or_else(|| path.to_owned())
    }

    pub async fn create(&self, branch: &str, base: &str, c: &CancelSignal) -> Res<Worktree> {
        self.create_inner(branch, base, c, None, None).await
    }
    pub(crate) async fn create_authorized(
        &self,
        branch: &str,
        base: &str,
        c: &CancelSignal,
        permit: &EffectPermit,
        isolation: Option<&Arc<()>>,
    ) -> Res<Worktree> {
        self.create_inner(branch, base, c, Some(permit), isolation)
            .await
    }
    async fn create_inner(
        &self,
        branch: &str,
        base: &str,
        c: &CancelSignal,
        permit: Option<&EffectPermit>,
        isolation: Option<&Arc<()>>,
    ) -> Res<Worktree> {
        check(c, permit)?;
        if (!branch.is_empty() && reserved_branch(branch))
            || base.starts_with('-')
            || base.chars().any(char::is_control)
            || reserved(base)
        {
            return Err("invalid or reserved branch/base".into());
        }
        let base = if base.is_empty() { "HEAD" } else { base };
        let out = self
            .run(
                &self.project,
                &[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{base}^{{commit}}"),
                ],
                c,
            )
            .await?;
        let base = oid(&out)?.to_string();
        if !branch.is_empty() {
            self.run(
                &self.project,
                &["check-ref-format", &format!("refs/heads/{branch}")],
                c,
            )
            .await?;
            if self
                .reference(&format!("refs/heads/{branch}"), c)
                .await?
                .is_some()
            {
                return Err(format!("branch {branch} already exists"));
            }
        }
        let common = self.common(&self.project, c).await?;
        git::check_config(self.git.as_ref(), &self.project, c).await?;
        // Once an isolated checkout effect starts, wait for Git to report
        // whether it committed. The ordinary command timeout still applies.
        // Cancellation then rolls back known effects or returns the owner.
        let (_source, uninterrupted) = crate::cancel::CancelSource::new();
        let effect_cancel = if isolation.is_some() {
            &uninterrupted
        } else {
            c
        };
        for _ in 0..8 {
            let id = self.name(6)?;
            let path = self.root.join(&id);
            let auto_branch = branch.is_empty();
            let name = if auto_branch {
                auto(&id)
            } else {
                branch.to_owned()
            };
            check(c, permit)?;
            let Some(lease) = self.acquire(&id, true).await? else {
                continue;
            };
            if !parse::missing(&path)? || self.reference(&pin(&id), c).await?.is_some() {
                continue;
            }
            if auto_branch
                && self
                    .reference(&format!("refs/heads/{name}"), c)
                    .await?
                    .is_some()
            {
                continue;
            }
            let registration = tokio::select! {
                () = c.cancelled() => return Err("Git operation cancelled".into()),
                guard = self.registrations.write() => guard,
            };
            check(c, permit)?;
            if let Err(e) = self
                .run(
                    &self.project,
                    &["worktree", "add", "-b", &name, parse::text(&path)?, &base],
                    effect_cancel,
                )
                .await
            {
                // Even an exact path/branch/OID match can belong to a racing creator.
                // Only a successful add gives us authority to undo the checkout.
                return Err(format!(
                    "{e} (inspect {} and branch {name})",
                    path.display()
                ));
            }
            drop(registration);
            let mut record = Record {
                schema_version: 1,
                id: id.clone(),
                project: self.project.clone(),
                common: common.clone(),
                branch: name.clone(),
                automatic: auto_branch,
                base: base.clone(),
                pinned: false,
                exiting: false,
            };
            let mut saved = false;
            let publish = async {
                check(c, permit)?;
                let reference = pin(&id);
                match self.create_ref(&reference, &base, effect_cancel).await {
                    Ok(()) => record.pinned = true,
                    Err(e) if c.is_cancelled() => {
                        // The process may have exited after writing the ref. Without
                        // confirmation, never delete a potentially competing pin.
                        return Err(format!("{e} (inspect {reference})"));
                    }
                    Err(e) => self.warn(format!("worktree: could not pin {}: {e}", path.display())),
                }
                check(c, permit)?;
                let writer = Arc::clone(&lease);
                let intent = record.clone();
                blocking(move || writer.save(&intent)).await?;
                saved = true;
                #[cfg(test)]
                if let Some(on_saved) = &self.on_create_saved {
                    on_saved();
                }
                check(c, permit)
            }
            .await;
            if let Err(error) = publish {
                let rollback = self
                    .rollback_created(&path, &record, saved.then_some(&lease))
                    .await;
                return Err(match rollback {
                    Ok(()) => error,
                    Err(e) => format!("{error} (rollback: {e}, inspect {})", path.display()),
                });
            }
            let tree = Worktree {
                id: id.clone(),
                path,
                branch: name,
                base,
            };
            let active = Arc::new(Active {
                tree: tree.clone(),
                lease,
                busy: tokio::sync::Mutex::new(()),
                isolation: isolation.cloned(),
            });
            self.active.lock().unwrap().insert(id, active);
            return Ok(tree);
        }
        Err("worktree id collision limit reached".into())
    }

    async fn rollback_created(
        &self,
        path: &Path,
        record: &Record,
        saved: Option<&Arc<Lease>>,
    ) -> Res<()> {
        let (_source, cancel) = crate::cancel::CancelSource::new();
        let before = self.registered(path, record, &cancel).await?;
        if before.head != record.base {
            return Err("checkout HEAD changed".into());
        }
        rescue::check_tree(self.git.as_ref(), path, &cancel).await?;
        if self.registered(path, record, &cancel).await? != before {
            return Err("checkout changed".into());
        }
        self.run(
            &self.project,
            &["worktree", "remove", parse::text(path)?],
            &cancel,
        )
        .await?;
        let branch = format!("refs/heads/{}", record.branch);
        if !parse::missing(path)?
            || self.reference(&branch, &cancel).await?.as_deref() != Some(&record.base)
        {
            return Err("checkout or branch changed during rollback".into());
        }
        let tx = self
            .git
            .prepare(
                &self.project,
                &format!("delete {branch} {}", record.base),
                &cancel,
            )
            .await?;
        let safe = self.entries(&cancel).await.is_ok_and(|rows| {
            !rows.is_empty()
                && !rows
                    .iter()
                    .any(|row| row.branch == record.branch || row.path == path)
        });
        tx.finish(safe, &cancel).await?;
        if !safe {
            return Err("could not verify branch is unused during rollback".into());
        }
        if record.pinned {
            self.remove_ref(&pin(&record.id), &record.base, &cancel)
                .await?;
        }
        if let Some(lease) = saved {
            let lease = Arc::clone(lease);
            blocking(move || lease.remove()).await?;
        }
        Ok(())
    }
    async fn create_ref(&self, r: &str, base: &str, c: &CancelSignal) -> Res<()> {
        self.run(&self.project, &["update-ref", "--no-deref", r, base, ""], c)
            .await
            .map(|_| ())
    }
    async fn remove_ref(&self, r: &str, expected: &str, c: &CancelSignal) -> Res<()> {
        self.run(
            &self.project,
            &["update-ref", "--no-deref", "-d", r, expected],
            c,
        )
        .await
        .map(|_| ())
    }
    async fn reference(&self, name: &str, c: &CancelSignal) -> Res<Option<String>> {
        let bytes = self
            .run(
                &self.project,
                &[
                    "for-each-ref",
                    "--format=%(refname)%00%(objectname)%00%(symref)",
                    name,
                ],
                c,
            )
            .await?;
        for l in std::str::from_utf8(&bytes).map_err(err)?.lines() {
            let (refname, object, symbolic) = parse_ref_line(l)?;
            if refname != name {
                continue;
            }
            if !symbolic.is_empty() {
                return Err(format!("unexpected symbolic reference {refname}"));
            }
            return Ok(Some(object.into()));
        }
        Ok(None)
    }
    async fn refs(&self, prefix: &str, c: &CancelSignal) -> Res<Vec<(String, String)>> {
        let bytes = self
            .run(
                &self.project,
                &[
                    "for-each-ref",
                    "--format=%(refname)%00%(objectname)%00%(symref)",
                    prefix,
                ],
                c,
            )
            .await?;
        let mut refs = Vec::new();
        for l in std::str::from_utf8(&bytes).map_err(err)?.lines() {
            let (name, object, symbolic) = parse_ref_line(l)?;
            if !symbolic.is_empty() {
                if matches!(
                    prefix,
                    "refs/arbitrate/discarded/" | "refs/arbitrate/worktrees/"
                ) {
                    self.warn(format!("worktree gc: skip symbolic reference {name}"));
                    continue;
                }
                return Err(format!("unexpected symbolic reference {name}"));
            }
            refs.push((name.into(), object.into()));
        }
        Ok(refs)
    }
}

fn parse_ref_line(line: &str) -> Res<(&str, &str, &str)> {
    let mut parts = line.split('\0');
    let name = parts.next().ok_or("invalid ref")?;
    let object = oid(parts.next().ok_or("invalid object")?.as_bytes())?;
    let symbolic = parts.next().ok_or("missing symref field")?;
    if parts.next().is_some() {
        return Err("malformed git reference".into());
    }
    Ok((name, object, symbolic))
}
