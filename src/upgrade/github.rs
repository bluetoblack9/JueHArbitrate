//! Release API and asset transport. Never use reqwest's implicit redirect policy.
use super::{Channel, UpgradeError, asset::Asset, checksum, replace::permission};
use arbitrate_tools::cancel::CancelSignal;
use reqwest::{Client, Response, Url, header};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{path::Path, sync::OnceLock, time::Duration};
use tokio::{
    io::{AsyncSeekExt, AsyncWriteExt},
    time::{Instant, timeout},
};

#[derive(Deserialize)]
pub(super) struct Release {
    pub tag_name: String,
    pub body: Option<String>,
    pub assets: Option<Vec<Asset>>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

pub(super) fn token(primary: Option<&str>, fallback: Option<&str>) -> Option<String> {
    [primary, fallback]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|v| !v.is_empty())
        .map(str::to_owned)
}

pub(super) struct Github {
    client: OnceLock<Result<Client, UpgradeError>>,
    api: String,
    downloads: String,
    auth: Option<String>,
    pub total: Duration,
    pub headers: Duration,
    #[cfg(test)]
    staged: tokio::sync::Notify,
}

impl Default for Github {
    fn default() -> Self {
        Self {
            client: OnceLock::new(),
            api: "https://api.github.com".into(),
            downloads: "https://github.com".into(),
            auth: token(
                std::env::var("GITHUB_TOKEN").ok().as_deref(),
                std::env::var("GH_TOKEN").ok().as_deref(),
            ),
            total: Duration::from_secs(120),
            headers: Duration::from_secs(30),
            #[cfg(test)]
            staged: tokio::sync::Notify::new(),
        }
    }
}

fn transport(e: reqwest::Error) -> UpgradeError {
    UpgradeError::Network(e.without_url().to_string())
}
fn invalid() -> UpgradeError {
    UpgradeError::Verification("untrusted release URL".into())
}

impl Github {
    #[cfg(test)]
    pub fn local(base: &str) -> Self {
        assert!(base.starts_with("http://127.0.0.1:"));
        Self {
            api: base.into(),
            downloads: base.into(),
            auth: Some("fixture-token".into()),
            ..Self::default()
        }
    }
    fn client(&self) -> Result<&Client, UpgradeError> {
        self.client
            .get_or_init(|| {
                let builder = Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .user_agent("arbitrate-upgrader");
                #[cfg(test)]
                let builder = builder.no_proxy();
                builder.build().map_err(transport)
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    pub fn asset_url(
        &self,
        c: &Channel,
        raw: &str,
        tag: &str,
        name: &str,
    ) -> Result<Url, UpgradeError> {
        // Check the original segments before URL parsing can fold encoded dot segments.
        let path = raw
            .strip_prefix(&self.downloads)
            .and_then(|s| s.strip_prefix('/'))
            .ok_or_else(invalid)?;
        let mut parts = path.split('/');
        for expected in [c.owner.as_str(), &c.repo, "releases", "download", tag, name] {
            let part = parts.next().ok_or_else(invalid)?;
            if percent_encoding::percent_decode_str(part)
                .decode_utf8()
                .map_err(|_| invalid())?
                != expected
            {
                return Err(invalid());
            }
        }
        if parts.next().is_some() {
            return Err(invalid());
        }
        Url::parse(raw).map_err(|_| invalid())
    }

    async fn get(&self, mut url: Url, api: bool) -> Result<Response, UpgradeError> {
        let deadline = Instant::now() + self.total;
        let mut auth = self.auth.as_deref();
        let mut visited = std::collections::HashSet::new();
        for _ in 0..=10 {
            if !visited.insert(url.clone()) {
                return Err(invalid());
            }
            let Some(remaining) = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
            else {
                return Err(UpgradeError::Network("request timed out".into()));
            };
            let mut request = self.client()?.get(url.clone()).timeout(remaining);
            if api {
                request = request
                    .header(header::ACCEPT, "application/vnd.github+json")
                    .header("X-GitHub-Api-Version", "2022-11-28");
            }
            if let Some(t) = auth {
                request = request.bearer_auth(t);
            }
            let mut response = timeout(self.headers.min(remaining), request.send())
                .await
                .map_err(|_| UpgradeError::Network("response headers timed out".into()))?
                .map_err(transport)?;
            let status = response.status();
            if !api && matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                let location = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(invalid)?;
                let next = url.join(location).map_err(|_| invalid())?;
                let secure = next.scheme() == "https";
                #[cfg(test)]
                let secure = secure
                    || (self.api.starts_with("http://127.0.0.1:")
                        && next.scheme() == "http"
                        && next.host_str() == Some("127.0.0.1"));
                if !secure || next.password().is_some() || !next.username().is_empty() {
                    return Err(invalid());
                }
                // The initial, validated asset endpoint is the only authenticated download.
                auth = None;
                url = next;
                continue;
            }
            if (api && status.as_u16() == 200) || (!api && status.is_success()) {
                return Ok(response);
            }
            let detail = match status.as_u16() {
                404 if api => format!("no releases published for {} yet", url.path()),
                403 if api => "rate-limited or authentication required".to_string(),
                _ if api && auth.is_none() => {
                    let mut body = Vec::new();
                    while body.len() < 512
                        && let Some(chunk) = response.chunk().await.map_err(transport)?
                    {
                        body.extend_from_slice(&chunk[..chunk.len().min(512 - body.len())]);
                    }
                    let text = String::from_utf8_lossy(&body);
                    if text.contains('?') || text.contains("://") {
                        String::new()
                    } else {
                        text.chars().filter(|c| !c.is_control()).collect()
                    }
                }
                _ => String::new(),
            };
            return Err(UpgradeError::Network(format!("HTTP {status} {detail}")));
        }
        Err(invalid())
    }

    pub async fn latest(&self, c: &Channel) -> Result<Release, UpgradeError> {
        let url = Url::parse(&format!(
            "{}/repos/{}/{}/releases/latest",
            self.api, c.owner, c.repo
        ))
        .map_err(|_| invalid())?;
        let data = self
            .get(url, true)
            .await?
            .json::<Release>()
            .await
            .map_err(transport)?;
        if data.draft || data.prerelease {
            return Err(UpgradeError::Verification(
                "expected a published stable release".into(),
            ));
        }
        Ok(data)
    }

    pub async fn download(
        &self,
        dir: &Path,
        c: &Channel,
        tag: &str,
        asset: &Asset,
        sums: &Asset,
        cancel: &CancelSignal,
    ) -> Result<std::fs::File, UpgradeError> {
        if cancel.is_cancelled() {
            return Err(UpgradeError::Cancelled);
        }
        let url = self.asset_url(c, &asset.browser_download_url, tag, &asset.name)?;
        let checks = self.asset_url(c, &sums.browser_download_url, tag, &sums.name)?;
        let mut resp = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(UpgradeError::Cancelled),
            result = self.get(checks, false) => result?,
        };
        let mut parser = checksum::Checksums::new(&asset.name);
        loop {
            let chunk = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(UpgradeError::Cancelled),
                next = resp.chunk() => next.map_err(transport)?,
            };
            let Some(chunk) = chunk else { break };
            parser.push(&chunk)?;
        }
        let expected = parser.finish()?;
        let mut resp = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(UpgradeError::Cancelled),
            result = self.get(url, false) => result?,
        };
        let io = |e| permission(e, "stage archive in", dir);
        // A pathname could resolve to different bytes when extraction starts.
        // Keep this same file open until the worker finishes reading it.
        let std_file = tempfile::tempfile_in(dir).map_err(io)?;
        let mut file = tokio::fs::File::from_std(std_file);
        let mut hash = Sha256::new();
        let mut size = 0;
        let received = loop {
            let chunk = tokio::select! {
                biased;
                () = cancel.cancelled() => break Err(UpgradeError::Cancelled),
                next = resp.chunk() => match next {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => break Ok(()),
                    Err(err) => break Err(transport(err)),
                },
            };
            file.write_all(&chunk).await.map_err(io)?;
            #[cfg(test)]
            self.staged.notify_one();
            if cancel.is_cancelled() {
                break Err(UpgradeError::Cancelled);
            }
            hash.update(&chunk);
            size += chunk.len() as u64;
        };
        // Drain any outstanding blocking write before returning a cancellation
        // or transport error so the last handle cannot outlive this operation.
        let flushed = file.flush().await;
        received?;
        flushed.map_err(io)?;
        file.sync_all().await.map_err(io)?;
        if format!("{:x}", hash.finalize()) != expected {
            return Err(UpgradeError::Verification("SHA-256 mismatch".into()));
        }
        if asset.size > 0 && asset.size != size {
            return Err(UpgradeError::Verification("archive size mismatch".into()));
        }
        file.rewind().await.map_err(io)?;
        Ok(file.into_std().await)
    }
}

#[cfg(test)]
mod tests;
