//! Shared atomic file writes, restrictive directory permissions, and pure-`std` time/CSPRNG primitives.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
pub(crate) fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
pub(crate) fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// Ensures `dir` exists as a directory, creating any missing components with `0o700` on Unix.
/// Never modifies permissions on pre-existing ancestor or target directories.
pub fn ensure_dir_0700(dir: &Path) -> io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut cur = dir;
    loop {
        match std::fs::metadata(cur) {
            Ok(meta) if meta.is_dir() => break,
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!("not a directory: {}", cur.display()),
                ));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        missing.push(cur.to_path_buf());
        match cur.parent() {
            Some(parent) if !parent.as_os_str().is_empty() && parent != cur => cur = parent,
            _ => break,
        }
    }
    for sub in missing.into_iter().rev() {
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;

            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = std::fs::DirBuilder::new();
        match builder.create(&sub) {
            Ok(()) => {
                // Calibrate mode only on the newly created directory to counter restrictive umasks.
                set_mode(&sub, 0o700)?;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && sub.is_dir() => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Sets file mode `0o600` on Unix; no-op on non-Unix platforms.
pub fn set_file_mode_0600(path: &Path) -> io::Result<()> {
    set_mode(path, 0o600)
}

pub(crate) fn tmp_path(path: &Path) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().map(|s| s.to_owned()).unwrap_or_default();
    name.push(format!(".{}.{}.tmp", std::process::id(), n));
    path.with_file_name(name)
}

/// Atomically writes `data` to `path` with the given Unix file mode (`file_mode`).
pub fn write_atomic(path: &Path, data: &[u8], file_mode: u32) -> io::Result<()> {
    write_atomic_with_rename(path, data, file_mode, |from, to| std::fs::rename(from, to))
}

/// Atomically writes `data` to `path` with Unix file mode `0o600`.
pub fn write_atomic_0600(path: &Path, data: &[u8]) -> io::Result<()> {
    write_atomic(path, data, 0o600)
}

/// Atomically writes `data` to `path` using a custom rename function (for testing retry/failure paths).
pub(crate) fn write_atomic_with_rename<F>(
    path: &Path,
    data: &[u8],
    file_mode: u32,
    mut rename_fn: F,
) -> io::Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    const MAX_RENAME_RETRIES: u64 = 8;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_dir_0700(parent)?;
    }

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        opts.mode(file_mode);
    }

    let (tmp, mut file) = loop {
        let candidate = tmp_path(path);
        match opts.open(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };

    if let Err(e) = file.write_all(data).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    drop(file);

    if let Err(e) = set_mode(&tmp, file_mode) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    let mut attempt = 0u64;
    loop {
        match rename_fn(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(err)
                if attempt < MAX_RENAME_RETRIES
                    && (err.kind() == io::ErrorKind::PermissionDenied
                        || err.raw_os_error() == Some(32)) =>
            {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(5 * attempt));
            }
            Err(err) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(err);
            }
        }
    }
}

/// Returns the current UTC Unix timestamp in seconds.
pub fn unix_now_secs() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(e) => {
            let secs = e.duration().as_secs();
            i64::try_from(secs).map(|s| -s).unwrap_or(i64::MIN)
        }
    }
}

/// Converts Unix epoch seconds to UTC `(year, month, day, hour, minute, second)` using
/// Howard Hinnant's civil calendar algorithm with `i128` intermediates.
pub fn civil_from_unix_secs(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let secs_i128 = i128::from(secs);
    let days = secs_i128.div_euclid(86_400);
    let sod = secs_i128.rem_euclid(86_400) as u32;
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i128::from(month <= 2);

    (year as i64, month as u32, day as u32, hour, minute, second)
}

/// Formats Unix epoch seconds as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`) for years `0..=9999`,
/// or `Unix seconds: <secs>` when out of range.
pub fn format_rfc3339_utc(secs: i64) -> String {
    let (year, month, day, hour, minute, second) = civil_from_unix_secs(secs);
    if (0..=9999).contains(&year) {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
    } else {
        format!("Unix seconds: {secs}")
    }
}

/// Formats Unix epoch seconds as 15-character `YYYYMMDD-HHMMSS` for years `0..=9999`.
pub fn format_compact_utc(secs: i64) -> io::Result<String> {
    let (year, month, day, hour, minute, second) = civil_from_unix_secs(secs);
    if !(0..=9999).contains(&year) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("year out of range for compact UTC format: {year}"),
        ));
    }
    Ok(format!(
        "{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}"
    ))
}

/// Reads 8 cryptographically strong random bytes from the operating system.
pub fn random_bytes_8() -> io::Result<[u8; 8]> {
    let mut buf = [0u8; 8];
    fill_random_bytes(&mut buf)?;
    Ok(buf)
}

#[cfg(unix)]
pub(crate) fn fill_random_bytes(buf: &mut [u8]) -> io::Result<()> {
    use std::io::Read;

    std::fs::File::open("/dev/urandom")?.read_exact(buf)
}

#[cfg(windows)]
pub(crate) fn fill_random_bytes(buf: &mut [u8]) -> io::Result<()> {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            h_alg: *mut core::ffi::c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }

    let len =
        u32::try_from(buf.len()).map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
    // SAFETY: `buf` is writable for `len` bytes throughout the call. The system
    // preferred RNG flag requires a null algorithm handle.
    let status = unsafe {
        BCryptGenRandom(
            core::ptr::null_mut(),
            buf.as_mut_ptr(),
            len,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::other(format!(
            "BCryptGenRandom failed: NTSTATUS 0x{status:08x}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(label: &str) -> Self {
            let n = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "arbitrate-state-atomic-test-{label}-{}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn list_tmp_files(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .expect("read_dir")
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                let is_tmp = path.extension().and_then(|e| e.to_str()) == Some("tmp");
                is_tmp.then_some(path)
            })
            .collect()
    }

    #[test]
    fn write_atomic_0600_creates_and_replaces_without_tmp_leftovers() {
        let tmp = TestTempDir::new("create-replace");
        let nested_dir = tmp.path().join("nested").join("sub");
        let target = nested_dir.join("data.json");

        write_atomic_0600(&target, b"first").expect("initial write");
        assert_eq!(std::fs::read(&target).expect("read first"), b"first");
        assert!(list_tmp_files(&nested_dir).is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = std::fs::metadata(&target)
                .expect("file meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);

            let dir_mode = std::fs::metadata(&nested_dir)
                .expect("dir meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        write_atomic_0600(&target, b"second-payload").expect("replace write");
        assert_eq!(
            std::fs::read(&target).expect("read second"),
            b"second-payload"
        );
        assert!(list_tmp_files(&nested_dir).is_empty());
    }

    #[test]
    fn write_atomic_retries_sharing_violation_then_succeeds() {
        let tmp = TestTempDir::new("retry-sharing");
        let target = tmp.path().join("shared.txt");

        let mut attempts = 0usize;
        write_atomic_with_rename(&target, b"after-retry", 0o600, |from, to| {
            attempts += 1;
            if attempts == 1 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected permission denied",
                ));
            }
            if attempts == 2 {
                return Err(io::Error::from_raw_os_error(32));
            }
            std::fs::rename(from, to)
        })
        .expect("should succeed after 2 sharing violations");

        assert_eq!(attempts, 3);
        assert_eq!(std::fs::read(&target).expect("read target"), b"after-retry");
        assert!(list_tmp_files(tmp.path()).is_empty());
    }

    #[test]
    fn write_atomic_cleans_tmp_and_preserves_existing_on_permanent_failure() {
        let tmp = TestTempDir::new("perm-fail");
        let target = tmp.path().join("keep.txt");
        std::fs::write(&target, b"old").expect("seed existing file");

        let mut calls = 0usize;
        let err = write_atomic_with_rename(&target, b"new", 0o600, |_from, _to| {
            calls += 1;
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "permanent sharing violation",
            ))
        })
        .expect_err("permanent failure should error");

        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(calls, 9);
        assert_eq!(std::fs::read(&target).expect("old preserved"), b"old");
        assert!(list_tmp_files(tmp.path()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn ensure_dir_0700_sets_mode_on_all_new_dirs_without_modifying_existing() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TestTempDir::new("existing-mode");
        let existing = tmp.path().join("existing");
        std::fs::create_dir(&existing).expect("create existing");
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755))
            .expect("set 0755 on existing");

        let mid = existing.join("mid");
        let leaf = mid.join("leaf");
        ensure_dir_0700(&leaf).expect("ensure_dir_0700");

        let existing_mode = std::fs::metadata(&existing)
            .expect("existing meta")
            .permissions()
            .mode()
            & 0o777;
        let mid_mode = std::fs::metadata(&mid)
            .expect("mid meta")
            .permissions()
            .mode()
            & 0o777;
        let leaf_mode = std::fs::metadata(&leaf)
            .expect("leaf meta")
            .permissions()
            .mode()
            & 0o777;

        assert_eq!(existing_mode, 0o755);
        assert_eq!(mid_mode, 0o700);
        assert_eq!(leaf_mode, 0o700);
    }

    #[test]
    fn civil_and_rfc3339_handle_epoch_leap_year_and_pre_epoch() {
        assert!(unix_now_secs() > 1_000_000_000);
        assert_eq!(civil_from_unix_secs(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(format_rfc3339_utc(0), "1970-01-01T00:00:00Z");

        assert_eq!(
            civil_from_unix_secs(1_768_991_445),
            (2026, 1, 21, 10, 30, 45)
        );
        assert_eq!(format_rfc3339_utc(1_768_991_445), "2026-01-21T10:30:45Z");

        assert_eq!(
            civil_from_unix_secs(1_709_251_199),
            (2024, 2, 29, 23, 59, 59)
        );
        assert_eq!(format_rfc3339_utc(1_709_251_199), "2024-02-29T23:59:59Z");

        assert_eq!(civil_from_unix_secs(-1), (1969, 12, 31, 23, 59, 59));
        assert_eq!(format_rfc3339_utc(-1), "1969-12-31T23:59:59Z");

        let min_civil = civil_from_unix_secs(i64::MIN);
        assert!(min_civil.0 < 0);
        assert_eq!(
            format_rfc3339_utc(i64::MIN),
            format!("Unix seconds: {}", i64::MIN)
        );

        let max_civil = civil_from_unix_secs(i64::MAX);
        assert!(max_civil.0 > 9999);
        assert_eq!(
            format_rfc3339_utc(i64::MAX),
            format!("Unix seconds: {}", i64::MAX)
        );
    }

    #[test]
    fn format_compact_utc_matches_session_id_prefix_and_rejects_out_of_range() {
        let compact = format_compact_utc(1_768_991_445).expect("valid compact utc");
        assert_eq!(compact, "20260121-103045");
        assert_eq!(compact.len(), 15);

        // 0000-01-01T00:00:00Z = -62167219200
        assert_eq!(
            format_compact_utc(-62_167_219_200).expect("year 0000"),
            "00000101-000000"
        );
        // -0001-12-31T23:59:59Z = -62167219201
        let err_neg = format_compact_utc(-62_167_219_201).expect_err("year < 0 rejected");
        assert_eq!(err_neg.kind(), io::ErrorKind::InvalidInput);

        // 9999-12-31T23:59:59Z = 253402300799
        assert_eq!(
            format_compact_utc(253_402_300_799).expect("year 9999"),
            "99991231-235959"
        );
        // 10000-01-01T00:00:00Z = 253402300800
        let err_over = format_compact_utc(253_402_300_800).expect_err("year > 9999 rejected");
        assert_eq!(err_over.kind(), io::ErrorKind::InvalidInput);

        assert_eq!(
            format_compact_utc(i64::MIN)
                .expect_err("MIN rejected")
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            format_compact_utc(i64::MAX)
                .expect_err("MAX rejected")
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn random_bytes_8_produces_distinct_os_csprng_values() {
        let mut seen = HashSet::with_capacity(128);
        for _ in 0..128 {
            let bytes = random_bytes_8().expect("csprng bytes");
            assert_ne!(bytes, [0u8; 8]);
            assert!(seen.insert(bytes), "duplicate 8-byte csprng output");
        }
    }

    #[test]
    fn ensure_dir_0700_is_idempotent_on_existing_dir() {
        let tmp = TestTempDir::new("idempotent");
        let dir = tmp.path().join("a").join("b");
        ensure_dir_0700(&dir).expect("first call");
        ensure_dir_0700(&dir).expect("second call");
        assert!(dir.is_dir());
    }

    #[test]
    fn ensure_dir_0700_rejects_existing_non_directory() {
        let tmp = TestTempDir::new("non-dir");
        let file_path = tmp.path().join("regular.txt");
        let sentinel = b"do-not-touch";
        std::fs::write(&file_path, sentinel).expect("write regular file");

        let err_target = ensure_dir_0700(&file_path).expect_err("file as target");
        assert_eq!(err_target.kind(), io::ErrorKind::NotADirectory);
        assert_eq!(
            std::fs::read(&file_path).expect("read after target"),
            sentinel
        );

        let child_under_file = file_path.join("child").join("grandchild");
        let err_ancestor = ensure_dir_0700(&child_under_file).expect_err("file as ancestor");
        assert_eq!(err_ancestor.kind(), io::ErrorKind::NotADirectory);
        assert_eq!(
            std::fs::read(&file_path).expect("read after ancestor"),
            sentinel
        );
    }
}
