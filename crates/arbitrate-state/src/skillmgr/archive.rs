use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

use flate2::read::MultiGzDecoder;

use super::{
    MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_EXTRACTED_BYTES, MAX_PACKAGE_FILES, SkillMgrError, io_at,
    is_link,
};
use crate::fs_atomic::{ensure_private_dir, rename_with_retry, set_private_file_mode};
use crate::skill::INSTALL_SIDECAR_NAME;

const TAR_BLOCK_BYTES: u64 = 512;
const TAR_TRAILER_MAX_BYTES: u64 = 10 * 1024;

pub(super) fn safe_join_archive_path(
    dest: &Path,
    raw_bytes: &[u8],
) -> Result<PathBuf, SkillMgrError> {
    let invalid =
        || SkillMgrError::UnsafeArchivePath(String::from_utf8_lossy(raw_bytes).into_owned());
    if raw_bytes.starts_with(b"/") || raw_bytes.starts_with(b"\\") || raw_bytes.contains(&0) {
        return Err(invalid());
    }
    let mut joined = dest.to_owned();
    for part in raw_bytes.split(|&byte| matches!(byte, b'/' | b'\\')) {
        if part.is_empty() || part == b"." {
            continue;
        }
        if part.contains(&b':') || part.ends_with(b".") || part.ends_with(b" ") || is_device(part) {
            return Err(invalid());
        }

        #[cfg(unix)]
        let name = {
            use std::os::unix::ffi::OsStrExt;
            OsStr::from_bytes(part)
        };
        #[cfg(not(unix))]
        let name = OsStr::new(std::str::from_utf8(part).map_err(|_| invalid())?);
        joined.push(name);
    }
    Ok(joined)
}

fn is_device(part: &[u8]) -> bool {
    // Win32 looks at the stem before the first dot, ignoring trailing stem spaces.
    let mut stem = part.split(|&byte| byte == b'.').next().unwrap_or_default();
    while let Some(trimmed) = stem.strip_suffix(b" ") {
        stem = trimmed;
    }
    if [b"CON", b"PRN", b"AUX", b"NUL"]
        .iter()
        .any(|name| stem.eq_ignore_ascii_case(*name))
    {
        return true;
    }
    stem.split_at_checked(3).is_some_and(|(prefix, digit)| {
        (prefix.eq_ignore_ascii_case(b"COM") || prefix.eq_ignore_ascii_case(b"LPT"))
            && matches!(
                digit,
                [b'1'..=b'9'] | b"\xc2\xb9" | b"\xc2\xb2" | b"\xc2\xb3"
            )
    })
}

fn is_reserved_metadata(name: &OsStr) -> bool {
    name.as_encoded_bytes()
        .eq_ignore_ascii_case(INSTALL_SIDECAR_NAME.as_bytes())
}

pub(super) fn reject_reserved_metadata(source: &Path) -> Result<(), SkillMgrError> {
    for entry in fs::read_dir(source).map_err(|err| io_at(source, err))? {
        let entry = entry.map_err(|err| io_at(source, err))?;
        if is_reserved_metadata(&entry.file_name()) {
            return Err(SkillMgrError::ReservedMetadata(entry.path()));
        }
    }
    Ok(())
}

pub(super) fn copy_tree(
    source: &Path,
    destination: &Path,
    private: bool,
) -> Result<(), SkillMgrError> {
    require_dir(source)?;
    let absolute_source = fs::canonicalize(source).map_err(|err| io_at(source, err))?;
    let parent = parent_dir(destination);
    let absolute_parent = fs::canonicalize(parent).map_err(|err| io_at(parent, err))?;
    if absolute_parent.starts_with(&absolute_source) {
        return Err(unsafe_path(destination));
    }
    prepare_destination(destination, private)?;

    let mut budget = PackageBudget::new();
    let mut dirs = vec![(source.to_owned(), destination.to_owned())];
    while let Some((source, destination)) = dirs.pop() {
        require_dir(&source)?;
        for entry in fs::read_dir(&source).map_err(|err| io_at(&source, err))? {
            let entry = entry.map_err(|err| io_at(&source, err))?;
            let from = entry.path();
            let metadata = fs::symlink_metadata(&from).map_err(|err| io_at(&from, err))?;
            if is_link(&metadata) {
                return Err(unsafe_path(&from));
            }
            let to = destination.join(entry.file_name());
            if metadata.is_dir() {
                if entry.file_name() != ".git" {
                    create_dir(&to, private)?;
                    dirs.push((from, to));
                }
            } else if metadata.is_file() {
                budget.count_file()?;
                let input = open_regular_file(&from)?;
                budget.copy_file(input, &to, private)?;
            } else {
                return Err(unsafe_path(&from));
            }
        }
    }
    Ok(())
}

fn open_regular_file(path: &Path) -> Result<File, SkillMgrError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(crate::assets::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(|err| io_at(path, err))?;
    let meta = file.metadata().map_err(|err| io_at(path, err))?;
    if is_link(&meta) || !meta.is_file() {
        return Err(unsafe_path(path));
    }
    Ok(file)
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn unsafe_path(path: &Path) -> SkillMgrError {
    SkillMgrError::UnsafeArchivePath(path.to_string_lossy().into_owned())
}

fn require_dir(path: &Path) -> Result<(), SkillMgrError> {
    let metadata = fs::symlink_metadata(path).map_err(|err| io_at(path, err))?;
    if is_link(&metadata) || !metadata.is_dir() {
        return Err(unsafe_path(path));
    }
    Ok(())
}

fn create_dir(path: &Path, private: bool) -> Result<(), SkillMgrError> {
    if private {
        ensure_private_dir(path)
    } else {
        fs::create_dir_all(path)
    }
    .map_err(|err| io_at(path, err))
}

fn prepare_destination(path: &Path, private: bool) -> Result<(), SkillMgrError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !is_link(&meta) => {
            let mut entries = fs::read_dir(path).map_err(|err| io_at(path, err))?;
            if entries
                .next()
                .transpose()
                .map_err(|err| io_at(path, err))?
                .is_some()
            {
                return Err(unsafe_path(path));
            }
        }
        Ok(_) => return Err(unsafe_path(path)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(io_at(path, err)),
    }
    create_dir(path, private)
}

struct PackageBudget {
    files: usize,
    remaining: u64,
}

impl PackageBudget {
    fn new() -> Self {
        Self {
            files: 0,
            remaining: MAX_ARCHIVE_EXTRACTED_BYTES,
        }
    }

    fn count_file(&mut self) -> Result<(), SkillMgrError> {
        self.files += 1;
        if self.files > MAX_PACKAGE_FILES {
            return Err(SkillMgrError::ArchiveLimitExceeded(format!(
                "more than {MAX_PACKAGE_FILES} regular files"
            )));
        }
        Ok(())
    }

    fn copy_file(
        &mut self,
        input: impl Read,
        target: &Path,
        private: bool,
    ) -> Result<(), SkillMgrError> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(target).map_err(|err| io_at(target, err))?;
        let count = io::copy(&mut input.take(self.remaining.saturating_add(1)), &mut file)
            .map_err(|err| io_at(target, err))?;
        if count > self.remaining {
            return Err(SkillMgrError::ArchiveLimitExceeded(format!(
                "more than {MAX_ARCHIVE_EXTRACTED_BYTES} extracted bytes"
            )));
        }
        self.remaining -= count;
        if private {
            set_private_file_mode(target).map_err(|err| io_at(target, err))?;
        }
        Ok(())
    }
}

pub(super) fn extract_archive(
    source: &str,
    bytes: &[u8],
    parent: &Path,
    destination: &Path,
) -> Result<(), SkillMgrError> {
    prepare_destination(destination, true)?;
    let mut extractor = ArchiveExtractor {
        destination,
        entries: 0,
        budget: PackageBudget::new(),
        reserved: Vec::new(),
    };
    let path = source
        .split(['?', '#'])
        .next()
        .unwrap_or(source)
        .to_ascii_lowercase();
    if path.ends_with(".tar.gz") || path.ends_with(".tgz") {
        extractor.extract_tar(MultiGzDecoder::new(bytes))?;
    } else if path.ends_with(".tar") {
        extractor.extract_tar(bytes)?;
    } else if path.ends_with(".zip") {
        extractor.extract_zip(bytes)?;
    } else {
        return Err(SkillMgrError::UnsupportedArchive(source.to_owned()));
    }
    extractor.finish(parent)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    File,
    Directory,
    Skipped,
}

struct ArchiveExtractor<'a> {
    destination: &'a Path,
    entries: usize,
    budget: PackageBudget,
    reserved: Vec<PathBuf>,
}

impl ArchiveExtractor<'_> {
    fn extract_tar(&mut self, reader: impl Read) -> Result<(), SkillMgrError> {
        // Allow each accepted raw header one block plus up to one block of
        // padding, and a standard 10 KiB trailer around an exact-size payload.
        let raw_limit = MAX_ARCHIVE_EXTRACTED_BYTES
            + MAX_ARCHIVE_ENTRIES as u64 * TAR_BLOCK_BYTES * 2
            + TAR_TRAILER_MAX_BYTES;
        let mut raw = Vec::new();
        reader
            .take(raw_limit.saturating_add(1))
            .read_to_end(&mut raw)
            .map_err(|err| io_at(self.destination, err))?;
        if raw.len() as u64 > raw_limit {
            return Err(extracted_bytes_limit());
        }
        validate_tar_payload(&raw, self.destination)?;

        let mut archive = tar::Archive::new(Cursor::new(raw));
        let entries = archive
            .entries()
            .map_err(|err| io_at(self.destination, err))?;
        for entry in entries {
            let entry = entry.map_err(|err| io_at(self.destination, err))?;
            let path = entry.path_bytes().into_owned();
            let kind = match entry.header().entry_type() {
                tar::EntryType::Regular | tar::EntryType::Continuous => EntryKind::File,
                tar::EntryType::Directory => EntryKind::Directory,
                _ => EntryKind::Skipped,
            };
            self.extract_entry(&path, kind, entry)?;
        }
        Ok(())
    }

    fn extract_zip(&mut self, bytes: &[u8]) -> Result<(), SkillMgrError> {
        let destination = self.destination;
        let zip_err = |err: zip::result::ZipError| io_at(destination, err.into());
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(zip_err)?;
        if archive.len() > MAX_ARCHIVE_ENTRIES {
            return Err(too_many_entries());
        }
        // The ZIP reader coalesces duplicate names, so its count and iterator
        // cannot verify every entry when a central directory repeats a name.
        if archive.has_duplicate_names() {
            return Err(SkillMgrError::InvalidInput(
                "skill ZIP archive contains duplicate entry names".to_owned(),
            ));
        }
        for index in 0..archive.len() {
            let file = archive.by_index(index).map_err(zip_err)?;
            let path = file.name().map_err(zip_err)?.as_bytes().to_owned();
            let kind = if file.is_symlink()
                || file
                    .unix_mode()
                    .is_some_and(|mode| (mode & 0o170000) == 0o120000)
            {
                EntryKind::Skipped
            } else if file.is_dir() {
                EntryKind::Directory
            } else {
                EntryKind::File
            };
            self.extract_entry(&path, kind, file)?;
        }
        Ok(())
    }

    fn extract_entry(
        &mut self,
        path: &[u8],
        kind: EntryKind,
        reader: impl Read,
    ) -> Result<(), SkillMgrError> {
        self.entries += 1;
        if self.entries > MAX_ARCHIVE_ENTRIES {
            return Err(too_many_entries());
        }
        let target = safe_join_archive_path(self.destination, path)?;
        if target == self.destination {
            return match kind {
                EntryKind::File => Err(unsafe_path(&target)),
                EntryKind::Directory | EntryKind::Skipped => Ok(()),
            };
        }
        if target.file_name().is_some_and(is_reserved_metadata) {
            self.reserved.push(target.clone());
        }
        if kind == EntryKind::File {
            self.budget.count_file()?;
        }
        // Keep the file set consistent with the staged tree's eventual copy.
        let relative = target
            .strip_prefix(self.destination)
            .map_err(|_| unsafe_path(&target))?;
        let git_scope = if kind == EntryKind::Directory {
            relative
        } else {
            parent_dir(relative)
        };
        if git_scope.iter().any(|name| name == ".git") {
            return Ok(());
        }
        match kind {
            EntryKind::File => {
                create_dir(parent_dir(&target), true)?;
                self.budget.copy_file(reader, &target, true)
            }
            EntryKind::Directory => create_dir(&target, true),
            EntryKind::Skipped => Ok(()),
        }
    }

    fn finish(self, parent: &Path) -> Result<(), SkillMgrError> {
        let mut entries =
            fs::read_dir(self.destination).map_err(|err| io_at(self.destination, err))?;
        let mut wrapper = None;
        if let Some(entry) = entries
            .next()
            .transpose()
            .map_err(|err| io_at(self.destination, err))?
            && entries
                .next()
                .transpose()
                .map_err(|err| io_at(self.destination, err))?
                .is_none()
            && entry
                .file_type()
                .map_err(|err| io_at(&entry.path(), err))?
                .is_dir()
        {
            wrapper = Some(entry.path());
        }
        drop(entries);

        let root = wrapper.as_deref().unwrap_or(self.destination);
        reject_reserved_metadata(root)?;
        if !self.reserved.is_empty() {
            let physical_root = fs::canonicalize(root).map_err(|err| io_at(root, err))?;
            for candidate in self.reserved {
                let candidate_parent = parent_dir(&candidate);
                if candidate_parent == root
                    || fs::canonicalize(candidate_parent).is_ok_and(|path| path == physical_root)
                {
                    return Err(SkillMgrError::ReservedMetadata(candidate));
                }
            }
        }
        if let Some(wrapper) = wrapper {
            let parked = parent.join("unwrap");
            rename_with_retry(&wrapper, &parked).map_err(|err| io_at(&wrapper, err))?;
            fs::remove_dir(self.destination).map_err(|err| io_at(self.destination, err))?;
            rename_with_retry(&parked, self.destination)
                .map_err(|err| io_at(self.destination, err))?;
        }
        Ok(())
    }
}

fn validate_tar_payload(raw: &[u8], destination: &Path) -> Result<(), SkillMgrError> {
    let mut archive = tar::Archive::new(Cursor::new(raw));
    let entries = archive.entries().map_err(|err| io_at(destination, err))?;
    let mut offset = 0usize;
    let mut count = 0usize;
    let mut remaining = MAX_ARCHIVE_EXTRACTED_BYTES;
    for entry in entries {
        let entry = entry.map_err(|err| io_at(destination, err))?;
        let header_offset =
            usize::try_from(entry.raw_header_position()).map_err(|_| extracted_bytes_limit())?;
        // The cooked iterator hides GNU and PAX extension entries. Count the
        // raw headers in this gap and their bodies; entry.size() below retains
        // PAX size overrides for the visible entry.
        while offset < header_offset {
            let end = offset
                .checked_add(TAR_BLOCK_BYTES as usize)
                .ok_or_else(extracted_bytes_limit)?;
            let block = raw.get(offset..end).ok_or_else(extracted_bytes_limit)?;
            offset = consume_tar_header_block(block, end, destination, &mut count, &mut remaining)?;
        }

        if offset != header_offset {
            return Err(SkillMgrError::InvalidInput(
                "invalid tar entry framing".into(),
            ));
        }
        count += 1;
        if count > MAX_ARCHIVE_ENTRIES {
            return Err(too_many_entries());
        }
        let size = entry.size();
        let header = entry.header();
        let sparse = header.entry_type().is_gnu_sparse();
        let stored_size = if sparse {
            header.entry_size().map_err(|err| io_at(destination, err))?
        } else {
            size
        };
        count_tar_payload(&mut remaining, stored_size)?;
        let mut next_header = header_offset
            .checked_add(TAR_BLOCK_BYTES as usize)
            .ok_or_else(extracted_bytes_limit)?;
        if sparse && header.as_gnu().is_some_and(|header| header.is_extended()) {
            let mut more = true;
            while more {
                let end = next_header
                    .checked_add(TAR_BLOCK_BYTES as usize)
                    .ok_or_else(extracted_bytes_limit)?;
                let block = raw
                    .get(next_header..end)
                    .ok_or_else(extracted_bytes_limit)?;
                let mut extension = tar::GnuExtSparseHeader::new();
                extension.as_mut_bytes().copy_from_slice(block);
                more = extension.is_extended();
                next_header = end;
            }
        }
        offset = next_header
            .checked_add(padded_tar_size(stored_size)?)
            .ok_or_else(extracted_bytes_limit)?;
    }
    while offset < raw.len() {
        let end = offset
            .checked_add(TAR_BLOCK_BYTES as usize)
            .ok_or_else(extracted_bytes_limit)?;
        let Some(block) = raw.get(offset..end) else {
            if raw[offset..].iter().all(|&byte| byte == 0) {
                break;
            }
            return Err(SkillMgrError::InvalidInput(
                "invalid tar entry framing".into(),
            ));
        };
        if block.iter().all(|&byte| byte == 0) {
            break;
        }
        offset = consume_tar_header_block(block, end, destination, &mut count, &mut remaining)?;
    }
    Ok(())
}

fn consume_tar_header_block(
    block: &[u8],
    end: usize,
    destination: &Path,
    count: &mut usize,
    remaining: &mut u64,
) -> Result<usize, SkillMgrError> {
    *count += 1;
    if *count > MAX_ARCHIVE_ENTRIES {
        return Err(too_many_entries());
    }
    let header = tar::Header::from_byte_slice(block);
    let size = header.entry_size().map_err(|err| io_at(destination, err))?;
    count_tar_payload(remaining, size)?;
    end.checked_add(padded_tar_size(size)?)
        .ok_or_else(extracted_bytes_limit)
}

fn count_tar_payload(remaining: &mut u64, size: u64) -> Result<(), SkillMgrError> {
    if size > *remaining {
        return Err(extracted_bytes_limit());
    }
    *remaining -= size;
    Ok(())
}

fn padded_tar_size(size: u64) -> Result<usize, SkillMgrError> {
    let padded = size
        .checked_add(TAR_BLOCK_BYTES - 1)
        .map(|padded| padded / TAR_BLOCK_BYTES * TAR_BLOCK_BYTES)
        .ok_or_else(extracted_bytes_limit)?;
    usize::try_from(padded).map_err(|_| extracted_bytes_limit())
}

fn extracted_bytes_limit() -> SkillMgrError {
    SkillMgrError::ArchiveLimitExceeded(format!(
        "more than {MAX_ARCHIVE_EXTRACTED_BYTES} extracted bytes"
    ))
}

fn too_many_entries() -> SkillMgrError {
    SkillMgrError::ArchiveLimitExceeded(format!("more than {MAX_ARCHIVE_ENTRIES} entries"))
}
