use super::{Channel, UpgradeError};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub(super) struct Asset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
}
pub(super) struct Selection<'a> {
    pub binary: &'a str,
    pub archive: &'a Asset,
    pub checksum: &'a Asset,
    pub zip: bool,
}

fn unique<'a>(assets: &'a [Asset], name: &str) -> Result<&'a Asset, UpgradeError> {
    let mut matches = assets.iter().filter(|a| a.name == name);
    match (matches.next(), matches.next()) {
        (Some(asset), None) => Ok(asset),
        _ => Err(UpgradeError::Verification(format!(
            "missing or ambiguous release asset {name}"
        ))),
    }
}

pub(super) fn select<'a>(
    c: &'a Channel,
    version: &str,
    os: &str,
    arch: &str,
    assets: &'a [Asset],
) -> Result<Selection<'a>, UpgradeError> {
    let os = if os == "macos" { "darwin" } else { os };
    let arch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    let target = c
        .targets
        .get(&format!("{os}/{arch}"))
        .ok_or_else(|| UpgradeError::Other(format!("unsupported target {os}/{arch}")))?;
    let expand = |template: &str| {
        template
            .replace("{artifact_prefix}", &c.artifact_prefix)
            .replace("{version}", version)
    };
    let name = expand(&c.archive_template)
        .replace("{os}", os)
        .replace("{arch}", arch)
        .replace("{ext}", &target.ext);
    let zip = os == "windows";
    Ok(Selection {
        archive: unique(assets, &name)?,
        checksum: unique(assets, &expand(&c.checksum_template))?,
        zip,
        binary: if zip {
            &c.archive_binary.windows
        } else {
            &c.archive_binary.unix
        },
    })
}
