//! Shared release policy, verification, self-replacement and startup probes.
mod archive;
mod asset;
mod channel;
mod checkcache;
mod checksum;
mod github;
mod replace;
mod version;

#[cfg(test)]
mod tests;

use arbitrate_tools::cancel::CancelSignal;
use arbitrate_tui::ports::{
    BoxFuture, CheckCacheEntry, ReleaseInfo, UpgradeError, UpgradeOutcome, UpgradeRunOpts,
    UpgradeService,
};
use channel::Channel;
pub use checkcache::CheckCache;
use std::{path::PathBuf, sync::Arc};

pub fn cleanup_stale_old() {
    replace::cleanup_stale_old()
}

pub const IS_RELEASE_BUILD: bool = cfg!(arbitrate_release);
type Sink = Arc<dyn Fn(&str) + Send + Sync>;
enum Progress {
    All(Sink),
    Download(Sink),
}

pub struct Upgrader {
    channel: Result<Channel, UpgradeError>,
    current: &'static str,
    release: bool,
    os: &'static str,
    arch: &'static str,
    http: github::Github,
    cache: CheckCache,
    progress: Option<Progress>,
    #[cfg(test)]
    target: Option<PathBuf>,
}

pub fn guard_run(
    owner: &str,
    repo: &str,
    current: &str,
    release: bool,
    allow_dev: bool,
) -> Result<(), UpgradeError> {
    channel::validate_source(owner, repo)?;
    if !allow_dev && version::is_dev(current, release) {
        return Err(UpgradeError::DevBuildBlocked(
            "pass -upgrade-force to overwrite a local build".into(),
        ));
    }
    Ok(())
}

impl Upgrader {
    pub fn new(no_save: bool) -> Self {
        let channel = Channel::embedded();
        let (owner, repo) = channel
            .as_ref()
            .map(|c| (c.owner.as_str(), c.repo.as_str()))
            .unwrap_or_default();
        let cache = CheckCache::new(arbitrate_core::paths::home().ok(), owner, repo, no_save);
        Self {
            channel,
            current: env!("CARGO_PKG_VERSION"),
            release: IS_RELEASE_BUILD,
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            http: github::Github::default(),
            cache,
            progress: None,
            #[cfg(test)]
            target: None,
        }
    }
    pub fn with_progress(mut self, notify: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.progress = Some(Progress::All(Arc::new(notify)));
        self
    }

    /// Interactive clients already present the start and the typed run outcome.
    pub(crate) fn with_download_progress(
        mut self,
        notify: impl Fn(&str) + Send + Sync + 'static,
    ) -> Self {
        self.progress = Some(Progress::Download(Arc::new(notify)));
        self
    }

    pub async fn probe_on_start(&self, cancel: CancelSignal) -> Option<String> {
        let disabled = !self.channel_configured()
            || self.is_dev_build()
            || std::env::var_os("SEEK_NO_UPGRADE_CHECK").is_some_and(|v| !v.is_empty());
        self.cache
            .probe_with(self.current, disabled, cancel.clone(), || {
                self.check(cancel)
            })
            .await
    }

    fn notify(&self, line: String) {
        if let Some(Progress::All(sink)) = &self.progress {
            sink(&line);
        }
    }

    fn executable(&self) -> Result<PathBuf, UpgradeError> {
        #[cfg(test)]
        if let Some(path) = &self.target {
            return Ok(path.clone());
        }
        replace::resolve_exe_path()
    }

    async fn latest(
        &self,
        channel: &Channel,
        cancel: &CancelSignal,
    ) -> Result<github::Release, UpgradeError> {
        tokio::select! {
            biased;
            _=cancel.cancelled()=>Err(UpgradeError::Cancelled),
            release=self.http.latest(channel)=>release,
        }
    }

    async fn execute(
        &self,
        opts: UpgradeRunOpts,
        cancel: CancelSignal,
    ) -> Result<UpgradeOutcome, UpgradeError> {
        let c = self.channel.as_ref().map_err(Clone::clone)?;
        guard_run(
            &c.owner,
            &c.repo,
            self.current,
            self.release,
            opts.allow_dev,
        )?;
        if cancel.is_cancelled() {
            return Err(UpgradeError::Cancelled);
        }
        let target = self.executable()?;
        let dir = target
            .parent()
            .ok_or_else(|| UpgradeError::Other("no executable directory".into()))?
            .to_owned();
        self.notify(format!(
            "upgrade: checking {}/{} for releases…",
            c.owner, c.repo
        ));
        let release = self.latest(c, &cancel).await?;
        let tag = release.tag_name;
        let version = version::parse_tag(&tag)?;
        let from = self.current.to_string();
        if !version::newer(&from, &tag)? {
            self.notify(format!("upgrade: already on {from} (latest is {tag})"));
            return Ok(UpgradeOutcome::AlreadyLatest { current: from });
        }
        let selection = asset::select(
            c,
            version,
            self.os,
            self.arch,
            release.assets.as_deref().unwrap_or_default(),
        )?;
        let asset = selection.archive;
        if let Some(Progress::All(sink) | Progress::Download(sink)) = &self.progress {
            sink(&format!(
                "upgrade: {from} → {tag} ({}, {})",
                asset.name,
                human_bytes(asset.size)
            ));
        }
        let archive = self
            .http
            .download(&dir, c, &tag, asset, selection.checksum, &cancel)
            .await?;
        let binary = selection.binary.to_owned();
        let zip = selection.zip;
        let path = target.clone();
        // Once a worker owns the candidate, wait for cleanup or rollback even on cancellation.
        let size = install_worker(cancel, move |cancel| {
            if cancel.is_cancelled() {
                return Err(UpgradeError::Cancelled);
            }
            let candidate = archive::extract(archive, &dir, &binary, zip)?;
            if cancel.is_cancelled() {
                return Err(UpgradeError::Cancelled);
            }
            let size = candidate
                .as_file()
                .metadata()
                .map_err(|e| replace::permission(e, "inspect candidate", &dir))?
                .len();
            if opts.dry_run {
                candidate
                    .close()
                    .map_err(|e| replace::permission(e, "remove candidate", &dir))?;
            } else {
                replace::install(candidate, &path, &cancel)?;
            }
            Ok::<_, UpgradeError>(size)
        })
        .await?;
        if opts.dry_run {
            self.notify(format!(
                "upgrade: dry-run OK — checksum verified, would install {tag}"
            ));
            Ok(UpgradeOutcome::DryRunVerified { from, to: tag })
        } else {
            self.notify(format!(
                "upgrade: installed {tag} at {} ({})",
                target.display(),
                human_bytes(size)
            ));
            Ok(UpgradeOutcome::Upgraded { from, to: tag })
        }
    }
}

async fn install_worker(
    cancel: CancelSignal,
    work: impl FnOnce(CancelSignal) -> Result<u64, UpgradeError> + Send + 'static,
) -> Result<u64, UpgradeError> {
    // Dropping a JoinHandle detaches a blocking worker. Withdraw its permission
    // to install if the caller disappears before the final cancellation check.
    struct CancelOnDrop(arbitrate_tools::cancel::CancelSource);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    let (source, cancel) = cancel.child();
    let _guard = CancelOnDrop(source);
    tokio::task::spawn_blocking(move || work(cancel))
        .await
        .map_err(|e| UpgradeError::Other(e.to_string()))?
}

impl UpgradeService for Upgrader {
    fn channel_configured(&self) -> bool {
        self.channel.is_ok()
    }
    fn is_dev_build(&self) -> bool {
        version::is_dev(self.current, self.release)
    }
    fn check(
        &self,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<Option<ReleaseInfo>, UpgradeError>> {
        Box::pin(async move {
            let c = self.channel.as_ref().map_err(Clone::clone)?;
            let r = self.latest(c, &cancel).await?;
            if !version::newer(self.current, &r.tag_name)? {
                return Ok(None);
            }
            Ok(Some(ReleaseInfo {
                version: version::parse_tag(&r.tag_name)?.to_owned(),
                tag: r.tag_name,
                notes: r.body.unwrap_or_default(),
            }))
        })
    }
    fn run(
        &self,
        opts: UpgradeRunOpts,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<UpgradeOutcome, UpgradeError>> {
        Box::pin(self.execute(opts, cancel))
    }
    fn load_check_cache(&self) -> Option<CheckCacheEntry> {
        self.cache.load()
    }
    fn save_check_cache(&self, entry: &CheckCacheEntry) -> Result<(), String> {
        self.cache.save(entry)
    }
}

fn human_bytes(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1048576 => format!("{:.1} KB", n as f64 / 1024.0),
        1048576..1073741824 => format!("{:.2} MB", n as f64 / 1048576.0),
        _ => format!("{:.2} GB", n as f64 / 1073741824.0),
    }
}
