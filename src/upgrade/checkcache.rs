//! Startup-only policy. Explicit checks never consult or mutate this cache.
use super::{channel::validate_source, version};
use arbitrate_state::atomic::{ensure_dir_0700, unix_now_secs, write_atomic_0600};
use arbitrate_tools::cancel::CancelSignal;
use arbitrate_tui::ports::{CheckCacheEntry, ReleaseInfo, UpgradeError};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

#[derive(Clone)]
pub struct CheckCache {
    root: Option<PathBuf>,
    owner: String,
    repo: String,
    no_save: bool,
    pub(super) timeout: Duration,
}

#[derive(Serialize, Deserialize)]
struct Record {
    schema_version: u32,
    channel_owner: String,
    channel_repo: String,
    checked_at: i64,
    latest_tag: String,
}

fn fresh(now: i64, checked: i64) -> bool {
    checked > 0 && now.saturating_sub(checked) < 86400
}

impl CheckCache {
    pub fn new(root: Option<PathBuf>, owner: &str, repo: &str, no_save: bool) -> Self {
        Self {
            root,
            owner: owner.into(),
            repo: repo.into(),
            no_save,
            timeout: Duration::from_secs(8),
        }
    }

    fn valid(&self, e: &CheckCacheEntry) -> bool {
        e.schema_version == 1
            && e.channel_owner == self.owner
            && e.channel_repo == self.repo
            && (e.latest_tag.is_empty() || version::parse_tag(&e.latest_tag).is_ok())
    }

    pub fn load(&self) -> Option<CheckCacheEntry> {
        validate_source(&self.owner, &self.repo).ok()?;
        let path = self.root.as_ref()?.join("upgrade-check.json");
        let record: Record = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        let entry = CheckCacheEntry {
            schema_version: record.schema_version,
            channel_owner: record.channel_owner,
            channel_repo: record.channel_repo,
            checked_at: record.checked_at,
            latest_tag: record.latest_tag,
        };
        self.valid(&entry).then_some(entry)
    }

    pub fn save(&self, entry: &CheckCacheEntry) -> Result<(), String> {
        if self.no_save {
            return Ok(());
        }
        validate_source(&self.owner, &self.repo).map_err(|e| e.to_string())?;
        if !self.valid(entry) {
            return Err("invalid upgrade cache entry".into());
        }
        let root = self
            .root
            .as_ref()
            .ok_or("upgrade cache directory unavailable")?;
        let bytes = serde_json::to_vec(&Record {
            schema_version: 1,
            channel_owner: self.owner.clone(),
            channel_repo: self.repo.clone(),
            checked_at: entry.checked_at,
            latest_tag: entry.latest_tag.clone(),
        })
        .map_err(|e| e.to_string())?;
        ensure_dir_0700(root)
            .and_then(|()| write_atomic_0600(&root.join("upgrade-check.json"), &bytes))
            .map_err(|e| e.to_string())
    }

    pub async fn probe_with<F>(
        &self,
        current: &str,
        disabled: bool,
        cancel: CancelSignal,
        check: impl FnOnce() -> F,
    ) -> Option<String>
    where
        F: Future<Output = Result<Option<ReleaseInfo>, UpgradeError>>,
    {
        if disabled || cancel.is_cancelled() || validate_source(&self.owner, &self.repo).is_err() {
            return None;
        }
        let cache = self.clone();
        let entry = tokio::task::spawn_blocking(move || cache.load())
            .await
            .ok()
            .flatten();
        if cancel.is_cancelled() {
            return None;
        }
        if let Some(e) = entry.filter(|e| fresh(unix_now_secs(), e.checked_at)) {
            return version::newer(current, &e.latest_tag)
                .unwrap_or(false)
                .then_some(e.latest_tag);
        }
        let result = tokio::select! {
            biased;
            _=cancel.cancelled()=>return None,
            answer=tokio::time::timeout(self.timeout,check())=>answer,
        };
        let tag = match result {
            Ok(Ok(Some(release))) => Some(release.tag),
            Ok(Err(UpgradeError::Cancelled)) => return None,
            _ => None,
        };
        if !self.no_save && !cancel.is_cancelled() {
            let entry = CheckCacheEntry {
                schema_version: 1,
                channel_owner: self.owner.clone(),
                channel_repo: self.repo.clone(),
                checked_at: unix_now_secs(),
                latest_tag: tag.clone().unwrap_or_default(),
            };
            let cache = self.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if !cancel.is_cancelled() {
                    let _ = cache.save(&entry);
                }
            })
            .await;
        }
        tag
    }
}

#[test]
fn ttl_boundaries() {
    for (checked, expected) in [(0, false), (13601, true), (13600, false), (100001, true)] {
        assert_eq!(fresh(100000, checked), expected);
    }
}
