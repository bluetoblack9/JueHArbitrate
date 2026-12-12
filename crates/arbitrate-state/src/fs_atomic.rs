//! Filesystem primitives for persistent state and atomic workspace replacement.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::atomic::{self, civil_from_unix_secs, fill_random_bytes, tmp_path};

pub(crate) use crate::atomic::{format_rfc3339_utc, unix_now_secs};

#[cfg(windows)]
pub(crate) fn windows_file_identity(file: &File) -> io::Result<(u64, u64)> {
    use std::mem::MaybeUninit;
    use std::os::windows::io::{AsRawHandle, RawHandle};

    // BY_HANDLE_FILE_INFORMATION contains thirteen DWORDs, including three FILETIME pairs.
    #[repr(C)]
    struct FileInformation {
        attributes: u32,
        created: [u32; 2],
        accessed: [u32; 2],
        written: [u32; 2],
        volume: u32,
        size_high: u32,
        size_low: u32,
        num_links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(handle: RawHandle, out: *mut FileInformation) -> i32;
    }

    let mut out = MaybeUninit::<FileInformation>::uninit();
    // SAFETY: the handle is live and the output matches the documented Windows layout.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), out.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful call initialized the entire structure.
    let out = unsafe { out.assume_init() };
    Ok((
        u64::from(out.volume),
        u64::from(out.index_high) << 32 | u64::from(out.index_low),
    ))
}

#[derive(Debug)]
pub(crate) enum BoundedReadError {
    Io(io::Error),
    LineTooLong { line_no: usize, limit: usize },
    InvalidUtf8 { line_no: usize },
}

pub(crate) fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        use std::path::Component;

        if dir.as_os_str().is_empty() {
            return Ok(());
        }
        // Strip trailing separators and "." so the final filename is checked by O_NOFOLLOW.
        let components = dir.components();
        if matches!(components.clone().next_back(), Some(Component::ParentDir)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "private directory must not end in a parent component",
            ));
        }
        let directory_path: PathBuf = components.collect();
        atomic::ensure_dir_0700(&directory_path)?;
        // Set permissions on the opened directory so a final symlink cannot redirect chmod.
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(directory_path)?;
        directory.set_permissions(fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

pub(crate) use atomic::set_file_mode_0600 as set_private_file_mode;

pub(crate) fn atomic_write_bytes(path: &Path, data: &[u8], private_mode: bool) -> io::Result<()> {
    if !private_mode {
        return atomic_write_workspace_file(path, data, None);
    }
    if let Some(parent) = nonempty_parent(path) {
        ensure_private_dir(parent)?;
    }
    prepare_file(path, data, 0o600, Some(0o600))?.publish()
}

pub(crate) fn atomic_write_workspace_file(
    path: &Path,
    data: &[u8],
    mode: Option<u32>,
) -> io::Result<()> {
    prepare_workspace_file(path, data, mode)?.publish()
}

/// Writes and syncs an unpublished replacement in the destination directory.
pub(crate) fn prepare_workspace_file(
    path: &Path,
    data: &[u8],
    mode: Option<u32>,
) -> io::Result<PreparedWorkspaceFile> {
    if let Some(parent) = nonempty_parent(path) {
        fs::create_dir_all(parent)?;
    }
    prepare_file(path, data, 0o644, mode)
}

fn nonempty_parent(path: &Path) -> Option<&Path> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
}

struct TempFileGuard {
    path: PathBuf,
    published: bool,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Owns the synced replacement until it is published or dropped.
pub(crate) struct PreparedWorkspaceFile {
    temp: TempFileGuard,
    target: PathBuf,
    mode: Option<u32>,
}

impl PreparedWorkspaceFile {
    pub(crate) fn path(&self) -> &Path {
        &self.temp.path
    }

    /// Returns the effective Unix permissions, including the effect of umask on default mode.
    pub(crate) fn mode(&self) -> Option<u32> {
        self.mode
    }

    /// Publishes the same file that was prepared, by atomically replacing the destination.
    pub(crate) fn publish(self) -> io::Result<()> {
        self.publish_using(rename_with_retry)
    }

    fn publish_using(
        mut self,
        rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        rename(&self.temp.path, &self.target)?;
        self.temp.published = true;
        Ok(())
    }
}

fn prepare_file(
    path: &Path,
    data: &[u8],
    create_mode: u32,
    mode: Option<u32>,
) -> io::Result<PreparedWorkspaceFile> {
    prepare_file_with(path, data, create_mode, mode, File::write_all)
}

fn prepare_file_with(
    path: &Path,
    data: &[u8],
    _create_mode: u32,
    _mode: Option<u32>,
    write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
) -> io::Result<PreparedWorkspaceFile> {
    if path.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing file name",
        ));
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        // Keep contents private until the final permissions are set on the open file.
        opts.mode(_mode.map_or(_create_mode, |mode| mode & 0o600));
    }
    let mut short_base = None;
    let (temp, mut file) = loop {
        let candidate = tmp_path(short_base.as_deref().unwrap_or(path));
        match opts.open(&candidate) {
            Ok(file) => {
                break (
                    TempFileGuard {
                        path: candidate,
                        published: false,
                    },
                    file,
                );
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) if err.kind() == io::ErrorKind::InvalidFilename && short_base.is_none() => {
                // Appending the temporary suffix can exceed the filesystem's name limit.
                short_base = Some(path.with_file_name(".arbitrate-write"));
            }
            Err(err) => return Err(err),
        }
    };

    write(&mut file, data)?;
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;

        if let Some(mode) = _mode {
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        Some(file.metadata()?.permissions().mode() & 0o7777)
    };
    #[cfg(not(unix))]
    let mode = None;

    file.sync_all()?;
    drop(file);
    Ok(PreparedWorkspaceFile {
        temp,
        target: path.to_owned(),
        mode,
    })
}

#[cfg(test)]
fn write_with_injected_rename(
    path: &Path,
    data: &[u8],
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    prepare_workspace_file(path, data, None)?.publish_using(rename)
}

pub(crate) fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    rename_using(from, to, |from, to| fs::rename(from, to))
}

#[cfg(not(windows))]
fn rename_using(
    from: &Path,
    to: &Path,
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    rename(from, to)
}

#[cfg(windows)]
fn rename_using(
    from: &Path,
    to: &Path,
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    use std::time::Duration;

    const MAX_RETRIES: u64 = 6;
    for retry in 1..=MAX_RETRIES {
        match rename(from, to) {
            Err(err)
                if err.kind() == io::ErrorKind::PermissionDenied
                    || matches!(err.raw_os_error(), Some(32 | 33)) =>
            {
                std::thread::sleep(Duration::from_millis(5 * retry));
            }
            result => return result,
        }
    }
    rename(from, to)
}

pub(crate) fn remove_dir_all_force(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    ignore_not_found(clear_readonly_tree(path))?;

    ignore_not_found(fs::remove_dir_all(path))
}

pub(crate) fn remove_entry_force(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) => return ignore_not_found(Err(err)),
    };

    #[cfg(windows)]
    if is_reparse_point(&metadata) {
        use std::os::windows::fs::MetadataExt;

        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        return if metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 {
            ignore_not_found(fs::remove_dir(path))
        } else {
            ignore_not_found(fs::remove_file(path))
        };
    }

    if metadata.is_dir() {
        return remove_dir_all_force(path);
    }
    #[cfg(windows)]
    if metadata.is_file() {
        ignore_not_found(clear_readonly(path, &metadata))?;
    }
    ignore_not_found(fs::remove_file(path))
}

fn ignore_not_found(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(windows)]
fn clear_readonly(path: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    let mut permissions = metadata.permissions();
    if permissions.readonly() {
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "Windows clears a file attribute without changing the ACL"
        )]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

#[cfg(windows)]
fn clear_readonly_tree(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if is_reparse_point(&metadata) {
        return Ok(());
    }
    clear_readonly(path, &metadata)?;
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            ignore_not_found(clear_readonly_tree(&entry?.path()))?;
        }
    }
    Ok(())
}

pub(crate) fn read_lines_bounded(
    path: &Path,
    max_line_bytes: usize,
) -> Result<Vec<String>, BoundedReadError> {
    let file = File::open(path).map_err(BoundedReadError::Io)?;
    read_bounded(BufReader::new(file), max_line_bytes)
}

fn read_bounded(
    mut reader: impl BufRead,
    max_line_bytes: usize,
) -> Result<Vec<String>, BoundedReadError> {
    let mut lines = Vec::new();
    let mut line = Vec::new();
    let capacity_limit = max_line_bytes.saturating_add(2);
    loop {
        let chunk = reader.fill_buf().map_err(BoundedReadError::Io)?;
        let line_no = lines.len() + 1;
        let too_long = || BoundedReadError::LineTooLong {
            line_no,
            limit: max_line_bytes,
        };
        let eof = chunk.is_empty();
        if eof && line.is_empty() {
            return Ok(lines);
        }

        let newline = chunk.iter().position(|&byte| byte == b'\n');
        let part_len = newline.map_or(chunk.len(), |index| index + 1);
        if part_len > capacity_limit - line.len() {
            return Err(too_long());
        }
        let needed = line.len() + part_len;
        if needed > line.capacity() {
            let capacity = needed
                .max(line.capacity().saturating_mul(2))
                .min(capacity_limit);
            line.reserve_exact(capacity - line.len());
        }
        line.extend_from_slice(&chunk[..part_len]);
        reader.consume(part_len);

        if newline.is_some() {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
        }
        let finished = newline.is_some() || eof;
        // An unfinished line may exceed the byte limit only by a pending CR.
        let allowed = if !finished && line.last() == Some(&b'\r') {
            max_line_bytes.saturating_add(1)
        } else {
            max_line_bytes
        };
        if line.len() > allowed {
            return Err(too_long());
        }
        if finished {
            let line = String::from_utf8(std::mem::take(&mut line))
                .map_err(|_| BoundedReadError::InvalidUtf8 { line_no })?;
            lines.push(line);
        }
    }
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

pub(crate) fn opaque_hex_token_32() -> io::Result<String> {
    use std::fmt::Write;

    let mut bytes = [0; 16];
    fill_random_bytes(&mut bytes)?;
    let mut token = String::with_capacity(32);
    for byte in bytes {
        let _ = write!(token, "{byte:02x}");
    }
    Ok(token)
}

pub(crate) fn format_ymd_utc(epoch_secs: i64) -> String {
    let (year, month, day, _, _, _) = civil_from_unix_secs(epoch_secs);
    format!("{year:04}-{month:02}-{day:02}")
}

pub(crate) fn parse_ymd_utc(s: &str) -> Option<i64> {
    let [y1, y2, y3, y4, b'-', m1, m2, b'-', d1, d2] = s.as_bytes() else {
        return None;
    };
    let decimal = |digits: &[u8]| {
        digits.iter().try_fold(0i64, |n, &byte| {
            byte.is_ascii_digit()
                .then(|| n * 10 + i64::from(byte - b'0'))
        })
    };
    let year = decimal(&[*y1, *y2, *y3, *y4])?;
    let month = decimal(&[*m1, *m2])?;
    let day = decimal(&[*d1, *d2])?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    // Invert the civil calendar conversion by treating March as the first month.
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_from_march = (month + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let secs = (era * 146_097 + day_of_era - 719_468) * 86_400;
    (format_ymd_utc(secs) == s).then_some(secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::ffi::OsStr;
    use std::io::{BufReader, Read};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "arbitrate-fs-atomic-{}-{}",
                std::process::id(),
                NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).expect("create test directory");
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn count_temps(dir: &Path) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().path().extension() == Some(OsStr::new("tmp")))
            .count()
    }

    #[test]
    fn atomic_write_rename_failure_preserves_original() {
        let dir = TestDir::new();
        let target = dir.0.join("target");
        fs::write(&target, b"old").unwrap();

        let result = write_with_injected_rename(&target, b"new", |_, _| {
            Err(io::Error::other("rename fault"))
        });
        assert_eq!(result.unwrap_err().to_string(), "rename fault");
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(count_temps(&dir.0), 0);
    }

    #[test]
    fn atomic_write_creates_missing_parents_and_replaces_without_temps() {
        let dir = TestDir::new();
        let parent = dir.0.join("nested").join("deeper");
        let target = parent.join("state");

        atomic_write_bytes(&target, b"first", true).unwrap();
        assert_eq!(fs::read(&target).ok().as_deref(), Some(&b"first"[..]));
        assert_eq!(count_temps(&parent), 0);

        atomic_write_bytes(&target, b"second", true).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second");
        assert_eq!(count_temps(&parent), 0);
    }

    #[cfg(unix)]
    #[test]
    fn workspace_can_replace_a_file_with_a_full_length_basename() {
        let dir = TestDir::new();
        let path = dir.0.join("x".repeat(255));
        fs::write(&path, b"before").unwrap();

        atomic_write_workspace_file(&path, b"after", None).unwrap();

        assert_eq!(fs::read(path).unwrap(), b"after");
        assert_eq!(count_temps(&dir.0), 0);
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;

        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[cfg(unix)]
    fn chmod(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn private_write_tightens_its_parent_and_preserves_ancestors() {
        let dir = TestDir::new();
        chmod(&dir.0, 0o751);
        let private = dir.0.join("private");
        fs::create_dir(&private).unwrap();
        chmod(&private, 0o755);
        let target = private.join("state");
        fs::write(&target, b"old").unwrap();
        chmod(&target, 0o644);

        atomic_write_bytes(&target, b"new", true).unwrap();

        assert_eq!(mode(&private), 0o700);
        assert_eq!(mode(&target), 0o600);
        assert_eq!(mode(&dir.0), 0o751);
    }

    #[cfg(unix)]
    #[test]
    fn private_directory_alias_does_not_change_ancestor_permissions() {
        use std::os::unix::fs::symlink;

        let dir = TestDir::new();
        chmod(&dir.0, 0o751);
        let alias = dir.0.join("private");
        symlink(&dir.0, &alias).unwrap();

        for path in [alias.clone(), alias.join("."), alias.join("")] {
            let result = ensure_private_dir(&path);
            assert_eq!(mode(&dir.0), 0o751, "{}", path.display());
            assert!(result.is_err(), "{}", path.display());
        }
    }

    #[cfg(unix)]
    #[test]
    fn private_directory_parent_component_does_not_modify_ancestors() {
        let dir = TestDir::new();
        chmod(&dir.0, 0o751);
        let child = dir.0.join("child");

        let result = ensure_private_dir(&child.join(".."));

        assert_eq!(mode(&dir.0), 0o751);
        assert!(!child.exists());
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn workspace_write_applies_requested_mode_and_preserves_parent() {
        let dir = TestDir::new();
        chmod(&dir.0, 0o755);
        let target = dir.0.join("work");
        fs::write(&target, b"old").unwrap();
        chmod(&target, 0o600);

        atomic_write_workspace_file(&target, b"new", Some(0o751)).unwrap();

        assert_eq!(mode(&target), 0o751);
        assert_eq!(mode(&dir.0), 0o755);
        assert_eq!(fs::read(&target).unwrap(), b"new");

        atomic_write_bytes(&target, b"normal", false).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"normal");
        assert_eq!(mode(&target) & !0o644, 0);
        assert_eq!(mode(&dir.0), 0o755);
    }

    #[cfg(unix)]
    #[test]
    fn workspace_temp_is_private_before_bytes_are_written() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TestDir::new();
        let target = dir.0.join("work");
        let prepared = prepare_file_with(&target, b"private", 0o644, Some(0o600), |file, bytes| {
            assert_eq!(file.metadata()?.permissions().mode() & 0o077, 0);
            file.write_all(bytes)
        })
        .unwrap();
        prepared.publish().unwrap();
        assert_eq!(mode(&target), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn set_private_file_mode_tightens_existing_file() {
        let dir = TestDir::new();
        let target = dir.0.join("existing");
        fs::write(&target, b"existing").unwrap();
        chmod(&target, 0o644);

        set_private_file_mode(&target).unwrap();

        assert_eq!(mode(&target), 0o600);
    }

    #[test]
    fn prepared_workspace_write_publishes_the_staged_file() {
        let dir = TestDir::new();
        let target = dir.0.join("target");
        fs::write(&target, b"old").unwrap();

        let prepared = prepare_workspace_file(&target, b"new", Some(0o751)).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(count_temps(&dir.0), 1);
        #[cfg(unix)]
        assert_eq!(prepared.mode(), Some(0o751));
        #[cfg(not(unix))]
        assert_eq!(prepared.mode(), None);

        prepared.publish().unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new");
        #[cfg(unix)]
        assert_eq!(mode(&target), 0o751);
        assert_eq!(count_temps(&dir.0), 0);
    }

    #[test]
    fn dropping_unpublished_workspace_write_removes_temp() {
        let dir = TestDir::new();
        let target = dir.0.join("target");
        let prepared = prepare_workspace_file(&target, b"new", None).unwrap();
        assert_eq!(count_temps(&dir.0), 1);

        drop(prepared);

        assert!(!target.exists());
        assert_eq!(count_temps(&dir.0), 0);
    }

    #[test]
    fn rename_retries_transient_failures_only_on_windows() {
        let dir = TestDir::new();
        let source = dir.0.join("source");
        let target = dir.0.join("target");
        fs::write(&source, b"source").unwrap();
        let mut attempts = 0;

        let result = rename_using(&source, &target, |from, to| {
            attempts += 1;
            match attempts {
                1 => Err(io::ErrorKind::PermissionDenied.into()),
                2 => Err(io::Error::from_raw_os_error(32)),
                3 => Err(io::Error::from_raw_os_error(33)),
                _ => fs::rename(from, to),
            }
        });

        if cfg!(windows) {
            assert!(result.is_ok());
            assert_eq!(attempts, 4);
            assert_eq!(fs::read(target).unwrap(), b"source");
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(attempts, 1);
            assert!(source.exists());
            assert!(!target.exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_rename_limits_retries() {
        let dir = TestDir::new();
        let source = dir.0.join("source");
        let target = dir.0.join("target");
        let mut attempts = 0;

        let result = rename_using(&source, &target, |_, _| {
            attempts += 1;
            Err(io::Error::from_raw_os_error(33))
        });

        assert_eq!(result.unwrap_err().raw_os_error(), Some(33));
        assert_eq!(attempts, 7);
    }

    #[test]
    fn remove_dir_all_force_removes_readonly_contents_and_missing_is_ok() {
        let dir = TestDir::new();
        let tree = dir.0.join("tree");
        let objects = tree.join("objects");
        fs::create_dir_all(&objects).unwrap();
        let entry = objects.join("object");
        fs::write(&entry, b"readonly").unwrap();
        let mut permissions = fs::metadata(&entry).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&entry, permissions).unwrap();

        let result = remove_dir_all_force(&tree);
        let present = tree.exists();
        // Restore writable permissions for test-directory cleanup if deletion regresses.
        #[cfg(windows)]
        if present && let Ok(metadata) = fs::metadata(&entry) {
            clear_readonly(&entry, &metadata).unwrap();
        }
        assert!(result.is_ok(), "{result:?}");
        assert!(!present);
        assert!(remove_dir_all_force(&tree).is_ok());
    }

    #[test]
    fn remove_entry_force_removes_file_and_directory_and_missing_is_ok() {
        let dir = TestDir::new();
        let entry = dir.0.join("entry");
        fs::write(&entry, b"data").unwrap();

        remove_entry_force(&entry).unwrap();

        assert!(!entry.exists());
        fs::create_dir(&entry).unwrap();
        fs::write(entry.join("child"), b"data").unwrap();

        remove_entry_force(&entry).unwrap();

        assert!(!entry.exists());
        assert!(remove_entry_force(&entry).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn force_removal_does_not_follow_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = TestDir::new();
        let real = dir.0.join("real");
        fs::create_dir(&real).unwrap();
        let target = real.join("keep");
        fs::write(&target, b"keep").unwrap();
        let link = dir.0.join("link");
        symlink(&real, &link).unwrap();

        remove_entry_force(&link).unwrap();

        assert_eq!(
            fs::symlink_metadata(&link).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(fs::read(&target).unwrap(), b"keep");

        let tree = dir.0.join("tree");
        fs::create_dir(&tree).unwrap();
        symlink(&real, tree.join("nested_link")).unwrap();

        remove_dir_all_force(&tree).unwrap();

        assert!(!tree.exists());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }

    #[test]
    fn bounded_lines_accept_exact_limits_with_lf_crlf_and_eof() {
        let dir = TestDir::new();
        let path = dir.0.join("lines");
        fs::write(&path, "abc\nabc\r\n\n你").unwrap();

        assert_eq!(
            read_lines_bounded(&path, 3).unwrap(),
            ["abc", "abc", "", "你"]
        );
        fs::write(&path, b"\r\n\n").unwrap();
        assert_eq!(read_lines_bounded(&path, 0).unwrap(), ["", ""]);
        fs::write(&path, b"").unwrap();
        assert!(read_lines_bounded(&path, 0).unwrap().is_empty());
    }

    #[test]
    fn bounded_lines_report_oversized_and_invalid_utf8_line_numbers() {
        let dir = TestDir::new();
        let path = dir.0.join("lines");
        for oversized in [b"1234\n".as_slice(), b"1234\r\n", b"1234", b"123\r"] {
            fs::write(&path, [b"ok\n", oversized].concat()).unwrap();
            assert!(matches!(
                read_lines_bounded(&path, 3),
                Err(BoundedReadError::LineTooLong {
                    line_no: 2,
                    limit: 3
                })
            ));
        }
        fs::write(&path, b"ok\n\xff\n").unwrap();
        assert!(matches!(
            read_lines_bounded(&path, 3),
            Err(BoundedReadError::InvalidUtf8 { line_no: 2 })
        ));
    }

    #[test]
    fn bounded_lines_surface_open_errors() {
        let dir = TestDir::new();
        let path = dir.0.join("missing");
        assert!(matches!(
            read_lines_bounded(&path, 3),
            Err(BoundedReadError::Io(err)) if err.kind() == io::ErrorKind::NotFound
        ));
    }

    #[test]
    fn bounded_lines_stop_before_reading_the_rest_of_an_oversized_line() {
        let mut supplied_chunk = false;
        let oversized = std::io::BufReader::with_capacity(
            4096,
            BoundaryReader(move |buf: &mut [u8]| {
                if supplied_chunk {
                    return Err(io::Error::other("read past already oversized line"));
                }
                supplied_chunk = true;
                buf.fill(b'x');
                Ok(buf.len())
            }),
        );
        assert!(matches!(
            read_bounded(oversized, 64),
            Err(BoundedReadError::LineTooLong {
                line_no: 1,
                limit: 64
            })
        ));
    }

    struct BoundaryReader<F>(F);

    impl<F> Read for BoundaryReader<F>
    where
        F: FnMut(&mut [u8]) -> io::Result<usize>,
    {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            (self.0)(buf)
        }
    }

    #[test]
    fn bounded_lines_handle_crlf_split_across_chunks() {
        let input = BufReader::with_capacity(2, &b"123\r\n45"[..]);
        assert_eq!(read_bounded(input, 3).unwrap(), ["123", "45"]);
    }

    #[test]
    fn hash_encodes_sha256_as_lower_hex() {
        assert_eq!(
            sha256_hex(b"hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn opaque_tokens_have_32_lowercase_hex_characters_and_vary() {
        let mut tokens = HashSet::new();
        for _ in 0..32 {
            let token = opaque_hex_token_32().unwrap();
            assert_eq!(token.len(), 32);
            assert!(
                token
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            assert!(tokens.insert(token));
        }
    }

    #[test]
    fn utc_clock_returns_current_unix_seconds() {
        let now = unix_now_secs();
        let expected = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert!((expected - 1..=expected + 1).contains(&now));
    }

    #[test]
    fn utc_formatting_uses_the_previous_day_before_epoch() {
        assert_eq!(format_ymd_utc(-1), "1969-12-31");
        assert_eq!(format_rfc3339_utc(-1), "1969-12-31T23:59:59Z");
        assert_eq!(format_rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339_utc(1_709_251_199), "2024-02-29T23:59:59Z");
    }

    #[test]
    fn utc_date_parsing_is_strict_and_handles_gregorian_leap_days() {
        for (date, seconds) in [
            ("0000-01-01", -62_167_219_200),
            ("1969-12-31", -86_400),
            ("1970-01-01", 0),
            ("2000-02-29", 951_782_400),
            ("2024-02-29", 1_709_164_800),
            ("9999-12-31", 253_402_214_400),
        ] {
            assert_eq!(parse_ymd_utc(date), Some(seconds), "{date}");
            assert_eq!(format_ymd_utc(seconds), date);
        }
        for invalid in [
            "1900-02-29",
            "2023-02-29",
            "2024-02-30",
            "2024-00-01",
            "2024-13-01",
            "2024-03-00",
            "2024-04-31",
            "2024-2-29",
            "2024-02-29Z",
            "+024-02-29",
            "2024-01-+1",
            "2024-0é-1",
        ] {
            assert_eq!(parse_ymd_utc(invalid), None, "{invalid}");
        }
    }
}
