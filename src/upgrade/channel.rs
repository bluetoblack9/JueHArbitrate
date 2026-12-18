use super::UpgradeError;
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Channel {
    schema_version: u32,
    pub owner: String,
    pub repo: String,
    tag_prefix: String,
    pub artifact_prefix: String,
    pub archive_binary: Binaries,
    pub archive_template: String,
    pub checksum_template: String,
    pub targets: BTreeMap<String, Target>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binaries {
    pub unix: String,
    pub windows: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    rust_triple: String,
    pub ext: String,
}

const SOURCE: &str = include_str!("../../RELEASE-CHANNEL.json");
pub(super) fn validate_source(owner: &str, repo: &str) -> Result<(), UpgradeError> {
    if owner.is_empty() || repo.is_empty() {
        return Err(UpgradeError::Unconfigured);
    }
    if owner.eq_ignore_ascii_case("whyiyhw") && repo.eq_ignore_ascii_case("seek") {
        return Err(UpgradeError::ForbiddenChannel("upstream repository".into()));
    }
    if !owner
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        || owner.starts_with('-')
        || owner.ends_with('-')
        || matches!(repo, "." | "..")
        || !repo
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
    {
        return Err(UpgradeError::Other("invalid release repository".into()));
    }
    Ok(())
}

impl Channel {
    fn parse(source: &str) -> Result<Self, UpgradeError> {
        let config: Self = serde_json::from_str(source)
            .map_err(|e| UpgradeError::Other(format!("invalid release configuration: {e}")))?;
        let mut valid = config.schema_version == 1
            && config.tag_prefix == "v"
            && config.artifact_prefix == "arbitrate"
            && config.archive_template == "{artifact_prefix}_{version}_{os}_{arch}.{ext}"
            && config.checksum_template == "{artifact_prefix}_{version}_checksums.txt"
            && config.archive_binary.unix == "arbitrate"
            && config.archive_binary.windows == "arbitrate.exe"
            && config.targets.len() == 6;
        for (os, suffix, ext) in [
            ("darwin", "apple-darwin", "tar.gz"),
            ("linux", "unknown-linux-musl", "tar.gz"),
            ("windows", "pc-windows-msvc", "zip"),
        ] {
            for (arch, cpu) in [("amd64", "x86_64"), ("arm64", "aarch64")] {
                valid &= config
                    .targets
                    .get(&format!("{os}/{arch}"))
                    .is_some_and(|t| t.ext == ext && t.rust_triple == format!("{cpu}-{suffix}"));
            }
        }
        if !valid {
            return Err(UpgradeError::Other("invalid release layout".into()));
        }
        Ok(config)
    }

    pub fn embedded() -> Result<Self, UpgradeError> {
        let config = Self::parse(SOURCE)?;
        validate_source(&config.owner, &config.repo)?;
        Ok(config)
    }

    #[cfg(test)]
    pub fn new(owner: &str, repo: &str) -> Result<Self, UpgradeError> {
        validate_source(owner, repo)?;
        let mut config = Self::parse(SOURCE)?;
        config.owner = owner.into();
        config.repo = repo.into();
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_configuration_never_falls_back() {
        for (from, to) in [
            ("schema_version\": 1", "schema_version\": 2"),
            (
                "{artifact_prefix}_{version}_{os}",
                "{artifact_prefix}_{version}",
            ),
            ("arbitrate.exe", "other.exe"),
            ("x86_64-unknown-linux-musl", "x86_64-unknown-linux-gnu"),
            ("darwin/amd64", "darwin/x86_64"),
        ] {
            assert!(Channel::parse(&SOURCE.replace(from, to)).is_err(), "{from}");
        }
        for (owner, repo) in [
            ("demo", ""),
            ("", "repo"),
            (" owner", "repo"),
            ("demo", ".."),
            ("demo", "repo/extra"),
            ("demo", "a%2Fb"),
        ] {
            assert!(validate_source(owner, repo).is_err());
        }
    }
}
