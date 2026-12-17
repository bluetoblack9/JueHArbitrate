use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use flate2::read::MultiGzDecoder;
use tempfile::NamedTempFile;

use super::{UpgradeError, replace::permission};

const MAX_BINARY_SIZE: u64 = 128 * 1024 * 1024;

pub(super) fn extract(
    archive: File,
    dir: &Path,
    name: &str,
    zip: bool,
) -> Result<NamedTempFile, UpgradeError> {
    let mut candidate = tempfile::Builder::new()
        .prefix(".arbitrate-upgrade-bin-")
        .tempfile_in(dir)
        .map_err(|err| permission(err, "create upgrade candidate", dir))?;
    let mut found = false;

    if zip {
        let mut archive = zip::ZipArchive::new(archive).map_err(invalid_archive)?;
        archive
            .validate_header_consistency()
            .map_err(invalid_archive)?;
        let mut target = None;
        for (index, path) in archive.file_names_raw().enumerate() {
            if basename(path)? == name.as_bytes() && target.replace(index).is_some() {
                return Err(invalid_archive("duplicate target entry"));
            }
        }
        if let Some(index) = target {
            let mut entry = archive.by_index(index).map_err(invalid_archive)?;
            let file_type = entry.unix_mode().unwrap_or(0) & 0o170000;
            let regular = entry.is_file() && matches!(file_type, 0 | 0o100000);
            extract_entry(&mut entry, regular, &mut found, &mut candidate)?;
        }
    } else {
        let mut archive = tar::Archive::new(MultiGzDecoder::new(archive));
        for entry in archive.entries().map_err(invalid_archive)? {
            let mut entry = entry.map_err(invalid_archive)?;
            if basename(&entry.path_bytes())? == name.as_bytes() {
                let regular =
                    entry.header().entry_type().is_file() && !entry.path_bytes().ends_with(b"/");
                extract_entry(&mut entry, regular, &mut found, &mut candidate)?;
            }
        }
        // The tar end marker can precede the compressed stream footer.
        io::copy(&mut archive.into_inner(), &mut io::sink()).map_err(invalid_archive)?;
    }

    if !found {
        return Err(invalid_archive(format_args!("{name:?} missing")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        candidate
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o755))
            .map_err(|err| {
                permission(err, "set upgrade candidate permissions", candidate.path())
            })?;
    }
    candidate
        .flush()
        .and_then(|()| candidate.as_file().sync_all())
        .map_err(|err| permission(err, "flush and sync upgrade candidate", candidate.path()))?;
    Ok(candidate)
}

fn basename(path: &[u8]) -> Result<&[u8], UpgradeError> {
    if path.is_empty()
        || path.starts_with(b"/")
        || path.iter().any(|byte| matches!(byte, b'\\' | b':' | 0))
        || path.split(|&byte| byte == b'/').any(|part| part == b"..")
    {
        return Err(invalid_archive("unsafe entry path"));
    }
    let path = path.strip_suffix(b"/").unwrap_or(path);
    Ok(path.rsplit(|&byte| byte == b'/').next().unwrap_or_default())
}

fn extract_entry(
    entry: &mut impl Read,
    regular: bool,
    found: &mut bool,
    candidate: &mut NamedTempFile,
) -> Result<(), UpgradeError> {
    if !regular || *found {
        return Err(invalid_archive("duplicate or non-regular target entry"));
    }
    let path = candidate.path().to_owned();
    copy_binary(entry, candidate, &path)?;
    *found = true;
    Ok(())
}

fn copy_binary(
    entry: &mut impl Read,
    candidate: &mut impl Write,
    path: &Path,
) -> Result<(), UpgradeError> {
    let mut entry = entry.take(MAX_BINARY_SIZE + 1);
    let mut buffer = [0; 32 * 1024];
    let mut total = 0;
    loop {
        let count = match entry.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(invalid_archive(err)),
        };
        total += count as u64;
        if total > MAX_BINARY_SIZE {
            return Err(invalid_archive("target exceeds 128 MiB"));
        }
        candidate
            .write_all(&buffer[..count])
            .map_err(|err| permission(err, "write upgrade candidate", path))?;
    }
    if total == 0 {
        return Err(invalid_archive("empty target entry"));
    }
    Ok(())
}

fn invalid_archive(error: impl std::fmt::Display) -> UpgradeError {
    UpgradeError::Verification(format!("invalid upgrade archive: {error}"))
}

#[cfg(test)]
mod tests;
