//! Cross-process advisory file locking backed by `std::fs::File::try_lock()`.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

use arbitrate_state::atomic::ensure_dir_0700;

/// Held advisory cross-process lock; lock files stay on disk across runs (D08).
#[derive(Debug)]
pub struct FileLock {
    file: Option<File>,
}

impl FileLock {
    /// Non-blocking exclusive lock: returns `Ok(Some(lock))` on success, `Ok(None)` if held by
    /// another lock holder (`WouldBlock`), or `Err(io)` on real I/O or unsafe-path failures.
    pub fn try_lock(path: &Path) -> io::Result<Option<Self>> {
        let file = open_lock_file_rw(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file: Some(file) })),
            Err(TryLockError::WouldBlock) => {
                drop(file);
                Ok(None)
            }
            Err(TryLockError::Error(err)) => Err(err),
        }
    }

    /// An absent lock file requires no guard. Only real contention returns None.
    pub(crate) fn try_shared_if_exists(path: &Path) -> io::Result<Option<Self>> {
        let file = open_existing_readonly_nofollow(path)?;
        if let Some(existing) = &file {
            match existing.try_lock_shared() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(e)) => return Err(e),
            }
        }
        Ok(Some(Self { file }))
    }

    /// Blocking exclusive lock used by [`super::store::Store`] write mutations.
    pub(crate) fn lock_blocking(path: &Path) -> io::Result<Self> {
        let file = open_lock_file_rw(path)?;
        file.lock()?;
        Ok(Self { file: Some(file) })
    }

    /// Blocking shared lock on an existing lock file without creating any files or directories.
    /// Returns `Ok(None)` when `path` does not exist.
    pub(crate) fn lock_shared_if_exists(path: &Path) -> io::Result<Option<Self>> {
        if path.as_os_str().is_empty() {
            return Ok(None);
        }
        let Some(file) = open_existing_readonly_nofollow(path)? else {
            return Ok(None);
        };
        file.lock_shared()?;
        Ok(Some(Self { file: Some(file) }))
    }

    /// Idempotently unlocks and closes the underlying file descriptor.
    pub fn unlock(mut self) -> io::Result<()> {
        if let Some(file) = self.file.take() {
            file.unlock()?;
        }
        Ok(())
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
        }
    }
}

fn open_lock_file_rw(path: &Path) -> io::Result<File> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "routines: empty lock path",
        ));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_dir_0700(parent)?;
    }

    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let file = opts.open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "routines: lock path is not a regular file: {}",
                    path.display()
                ),
            ));
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        Ok(file)
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        let file = opts.open(path)?;
        let meta = file.metadata()?;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "routines: lock path is not a regular file: {}",
                    path.display()
                ),
            ));
        }
        Ok(file)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let file = opts.open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "routines: lock path is not a regular file: {}",
                    path.display()
                ),
            ));
        }
        Ok(file)
    }
}

/// Open the existing lock or job table without following links or waiting
/// for a FIFO peer. Validate the opened handle, not just the directory entry.
pub(super) fn open_existing_readonly_nofollow(path: &Path) -> io::Result<Option<File>> {
    open_existing_nofollow(path, false)
}

/// Verify an existing lock can be opened for writing without creating or locking it.
pub(super) fn check_lock_access(path: &Path) -> io::Result<()> {
    if let Some(file) = open_existing_nofollow(path, true)?
        && file.metadata()?.permissions().readonly()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("read-only lock: {}", path.display()),
        ));
    }
    Ok(())
}

fn open_existing_nofollow(path: &Path, writable: bool) -> io::Result<Option<File>> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(writable);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let file = match opts.open(path) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("routines: path is not a regular file: {}", path.display()),
            ));
        }
        Ok(Some(file))
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        let file = match opts.open(path) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let meta = file.metadata()?;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("routines: path is not a regular file: {}", path.display()),
            ));
        }
        Ok(Some(file))
    }

    #[cfg(not(any(unix, windows)))]
    {
        let file = match opts.open(path) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("routines: path is not a regular file: {}", path.display()),
            ));
        }
        Ok(Some(file))
    }
}
