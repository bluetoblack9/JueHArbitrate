use std::ffi::{CStr, CString, OsStr};
use std::fs::{self, File};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use super::changed_directory;

pub(super) struct Directory {
    path: PathBuf,
    file: File,
}

impl Directory {
    pub(super) fn open(path: &Path, create: bool, private: bool) -> io::Result<Self> {
        let mut components = path.components();
        if components.next() != Some(Component::RootDir) {
            return Err(changed_directory());
        }
        let mut file = File::open("/")?;
        for component in components {
            let Component::Normal(name) = component else {
                return Err(changed_directory());
            };
            let name = c_string(name)?;
            file = match open_dir(&file, &name) {
                Ok(next) => next,
                Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                    let mode = if private { 0o700 } else { 0o755 };
                    // SAFETY: file is a live directory handle and name is a single C path segment.
                    let created = unsafe { libc::mkdirat(file.as_raw_fd(), name.as_ptr(), mode) };
                    if created != 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::AlreadyExists {
                            return Err(error);
                        }
                    }
                    let next = open_dir(&file, &name)?;
                    if private && created == 0 {
                        next.set_permissions(fs::Permissions::from_mode(0o700))?;
                    }
                    next
                }
                Err(error) => return Err(error),
            };
        }
        Ok(Self {
            path: path.to_owned(),
            file,
        })
    }

    pub(super) fn check_current(&self) -> io::Result<()> {
        let current = Self::open(&self.path, false, false)?;
        let original = self.file.metadata()?;
        let observed = current.file.metadata()?;
        if (original.dev(), original.ino()) == (observed.dev(), observed.ino()) {
            Ok(())
        } else {
            Err(changed_directory())
        }
    }

    pub(super) fn create_temp(&self, name: &str, private: bool) -> io::Result<File> {
        let name = c_string(OsStr::new(name))?;
        let mode: libc::c_uint = if private { 0o600 } else { 0o644 };
        // SAFETY: the directory descriptor is live and the filename is a single C path segment.
        let fd = unsafe {
            libc::openat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
                mode,
            )
        };
        from_fd(fd)
    }

    pub(super) fn publish(&self, temp: &str, target: &str) -> io::Result<()> {
        let temp = c_string(OsStr::new(temp))?;
        let target = c_string(OsStr::new(target))?;
        // SAFETY: both names are C strings relative to the same live directory descriptor.
        let result = unsafe {
            libc::linkat(
                self.file.as_raw_fd(),
                temp.as_ptr(),
                self.file.as_raw_fd(),
                target.as_ptr(),
                0,
            )
        };
        status(result)
    }

    pub(super) fn remove(&self, target: &str) -> io::Result<()> {
        let target = c_string(OsStr::new(target))?;
        let mut stat = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: stat is writable and the other arguments refer to a live directory and C name.
        let result = unsafe {
            libc::fstatat(
                self.file.as_raw_fd(),
                target.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        status(result)?;
        // SAFETY: fstatat initialized the structure on success.
        let mode = unsafe { stat.assume_init() }.st_mode & libc::S_IFMT;
        if !matches!(mode, libc::S_IFREG | libc::S_IFLNK) {
            return Err(io::Error::other(
                "agent definition is not a file or symbolic link",
            ));
        }
        self.unlink(&target)
    }

    pub(super) fn remove_temp(&self, temp: &str) -> io::Result<()> {
        self.unlink(&c_string(OsStr::new(temp))?)
    }

    fn unlink(&self, name: &CStr) -> io::Result<()> {
        // SAFETY: self.file is live, name is a C string, and flags 0 never remove a directory.
        status(unsafe { libc::unlinkat(self.file.as_raw_fd(), name.as_ptr(), 0) })
    }
}

pub(super) fn directory_identity(path: &Path) -> io::Result<Option<(u64, u64)>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(meta.is_dir().then(|| (meta.dev(), meta.ino()))),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn open_dir(parent: &File, name: &CStr) -> io::Result<File> {
    // SAFETY: the directory descriptor is live and the filename is a single C path segment.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    from_fd(fd)
}

fn c_string(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_bytes()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

fn from_fd(fd: libc::c_int) -> io::Result<File> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: successful openat returns a newly owned descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

fn status(result: libc::c_int) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
