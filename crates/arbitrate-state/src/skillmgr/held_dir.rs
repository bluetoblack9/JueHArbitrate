//! Single-component filesystem operations relative to an opened directory.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{File, Permissions};
use std::io::{self, Write};
use std::mem::{self, MaybeUninit};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::ptr::NonNull;

use crate::fs_atomic::opaque_hex_token_32;

pub(super) struct HeldDir<'dir>(&'dir File);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum NodeKind {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug)]
pub(super) struct Node {
    pub(super) kind: NodeKind,
    pub(super) dev: u64,
    pub(super) ino: u64,
}

impl<'dir> HeldDir<'dir> {
    pub(super) fn new(directory: &'dir File) -> Self {
        Self(directory)
    }

    pub(super) fn child(&self, name: &OsStr) -> io::Result<File> {
        self.open_at(&component(name)?, libc::O_RDONLY | libc::O_DIRECTORY, 0)
    }

    pub(super) fn open(&self, name: &OsStr) -> io::Result<File> {
        self.open_regular(name, libc::O_RDONLY, 0)
    }

    pub(super) fn open_lock(&self, name: &OsStr, mode: libc::mode_t) -> io::Result<File> {
        self.open_regular(name, libc::O_RDWR | libc::O_CREAT, mode)
    }

    pub(super) fn create_file(&self, name: &OsStr, mode: libc::mode_t) -> io::Result<File> {
        self.open_regular(name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, mode)
    }

    fn open_regular(
        &self,
        name: &OsStr,
        flags: libc::c_int,
        mode: libc::mode_t,
    ) -> io::Result<File> {
        // A FIFO in place of a file must not block the open before the type check.
        let file = self.open_at(&component(name)?, flags | libc::O_NONBLOCK, mode)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a regular file",
            ));
        }
        Ok(file)
    }

    fn open_at(&self, name: &CStr, flags: libc::c_int, mode: libc::mode_t) -> io::Result<File> {
        let flags = flags | libc::O_CLOEXEC | libc::O_NOFOLLOW;
        // SAFETY: The directory FD is borrowed, and name is a live NUL-terminated string.
        let fd = unsafe { libc::openat(self.fd(), name.as_ptr(), flags, mode as libc::c_int) };
        if fd == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: A successful openat returns a new, owned descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn stat(&self, name: &OsStr) -> io::Result<Node> {
        let name = component(name)?;
        let mut metadata = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: The FD and name are live, and metadata is writable for one stat.
        status(unsafe {
            libc::fstatat(
                self.fd(),
                name.as_ptr(),
                metadata.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        // SAFETY: fstatat initialized metadata on success.
        let metadata = unsafe { metadata.assume_init() };
        let kind = match metadata.st_mode & libc::S_IFMT {
            libc::S_IFREG => NodeKind::File,
            libc::S_IFDIR => NodeKind::Directory,
            libc::S_IFLNK => NodeKind::Symlink,
            _ => NodeKind::Other,
        };
        Ok(Node {
            kind,
            #[cfg(target_os = "macos")]
            dev: metadata.st_dev as u64,
            #[cfg(target_os = "linux")]
            dev: metadata.st_dev,
            ino: metadata.st_ino,
        })
    }

    pub(super) fn mkdir(&self, name: &OsStr, mode: libc::mode_t) -> io::Result<()> {
        let name = component(name)?;
        // SAFETY: The FD and the name are live through the syscall.
        status(unsafe { libc::mkdirat(self.fd(), name.as_ptr(), mode) })
    }

    pub(super) fn rename_exclusive(&self, source: &OsStr, target: &OsStr) -> io::Result<()> {
        let source = component(source)?;
        let target = component(target)?;
        #[cfg(target_os = "macos")]
        let result = unsafe {
            // SAFETY: Both names are live C strings relative to the borrowed FD.
            libc::renameatx_np(
                self.fd(),
                source.as_ptr(),
                self.fd(),
                target.as_ptr(),
                libc::RENAME_EXCL,
            )
        };
        #[cfg(target_os = "linux")]
        let result = unsafe {
            // SAFETY: renameat2 borrows the directory FD and the two NUL-terminated names.
            libc::syscall(
                libc::SYS_renameat2,
                self.fd(),
                source.as_ptr(),
                self.fd(),
                target.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn rename_replace(&self, source: &OsStr, target: &OsStr) -> io::Result<()> {
        let source = component(source)?;
        let target = component(target)?;
        // SAFETY: Both names are live C strings relative to the borrowed FD.
        status(unsafe { libc::renameat(self.fd(), source.as_ptr(), self.fd(), target.as_ptr()) })
    }

    pub(super) fn remove(&self, name: &OsStr) -> io::Result<()> {
        match self.remove_entry(name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    pub(super) fn remove_file(&self, name: &OsStr) -> io::Result<()> {
        self.unlink(name, 0)
    }

    fn remove_entry(&self, name: &OsStr) -> io::Result<()> {
        let node = self.stat(name)?;
        if node.kind != NodeKind::Directory {
            return self.unlink(name, 0);
        }

        let directory = self.child(name)?;
        verify_same_file(&directory, &node)?;
        let child = HeldDir::new(&directory);
        for entry in child.list()? {
            child.remove(&entry)?;
        }
        verify_same_file(&directory, &self.stat(name)?)?;
        self.unlink(name, libc::AT_REMOVEDIR)
    }

    fn unlink(&self, name: &OsStr, flags: libc::c_int) -> io::Result<()> {
        let name = component(name)?;
        // SAFETY: The FD and the name are live. unlinkat operates on the entry itself.
        status(unsafe { libc::unlinkat(self.fd(), name.as_ptr(), flags) })
    }

    pub(super) fn list(&self) -> io::Result<Vec<OsString>> {
        // Opening the directory again gives each enumeration its own stream offset.
        let directory = self.open_at(c".", libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        // SAFETY: The FD is live and denotes a directory.
        let stream = unsafe { libc::fdopendir(directory.as_raw_fd()) };
        let stream = DirStream(NonNull::new(stream).ok_or_else(io::Error::last_os_error)?);
        // fdopendir consumes the descriptor only on success; closedir will release it.
        mem::forget(directory);

        let mut names = Vec::new();
        loop {
            // SAFETY: errno_ptr is thread-local. The stream is live and
            // uniquely accessed, and readdir's buffer is consumed before the next call.
            unsafe {
                *errno_ptr() = 0;
                let entry = libc::readdir(stream.0.as_ptr());
                if entry.is_null() {
                    return match *errno_ptr() {
                        0 => Ok(names),
                        errno => Err(io::Error::from_raw_os_error(errno)),
                    };
                }
                let name = CStr::from_ptr((*entry).d_name.as_ptr()).to_bytes();
                if name != b"." && name != b".." {
                    names.push(OsString::from_vec(name.to_vec()));
                }
            }
        }
    }

    pub(super) fn write_atomic(&self, name: &OsStr, data: &[u8]) -> io::Result<()> {
        self.write_atomic_inner(name, data, 0o600, false)
    }

    pub(super) fn write_atomic_exclusive(
        &self,
        name: &OsStr,
        data: &[u8],
        mode: libc::mode_t,
    ) -> io::Result<()> {
        self.write_atomic_inner(name, data, mode, true)
    }

    fn write_atomic_inner(
        &self,
        name: &OsStr,
        data: &[u8],
        mode: libc::mode_t,
        exclusive: bool,
    ) -> io::Result<()> {
        component(name)?;
        let temporary = format!(".arbitrate-write-{}", opaque_hex_token_32()?);
        let temporary = OsStr::new(&temporary);
        let mut file = self.create_file(temporary, 0o600)?;
        let result = (|| {
            file.write_all(data)?;
            #[cfg(target_os = "macos")]
            let mode = u32::from(mode);
            file.set_permissions(Permissions::from_mode(mode))?;
            file.sync_all()?;
            verify_same_file(&file, &self.stat(temporary)?)?;
            if exclusive {
                self.rename_exclusive(temporary, name)
            } else {
                self.rename_replace(temporary, name)
            }
        })();
        if result.is_err()
            && let Ok(node) = self.stat(temporary)
            && verify_same_file(&file, &node).is_ok()
        {
            let _ = self.unlink(temporary, 0);
        }
        result
    }

    fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

#[cfg(target_os = "macos")]
fn errno_ptr() -> *mut libc::c_int {
    // SAFETY: __error returns the current thread's errno pointer.
    unsafe { libc::__error() }
}

#[cfg(target_os = "linux")]
fn errno_ptr() -> *mut libc::c_int {
    // SAFETY: __errno_location returns the current thread's errno pointer.
    unsafe { libc::__errno_location() }
}

fn verify_same_file(file: &File, node: &Node) -> io::Result<()> {
    let metadata = file.metadata()?;
    if metadata.dev() == node.dev && metadata.ino() == node.ino {
        Ok(())
    } else {
        Err(io::Error::other("directory entry changed during operation"))
    }
}

fn component(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a single directory entry name",
        ));
    }
    CString::new(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

fn status(result: libc::c_int) -> io::Result<()> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

struct DirStream(NonNull<libc::DIR>);

impl Drop for DirStream {
    fn drop(&mut self) {
        // SAFETY: The stream owns the directory descriptor and is closed once.
        unsafe { libc::closedir(self.0.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs::{self, File};
    use std::io::{self, Read};
    use std::os::unix::fs::{MetadataExt, symlink};
    use std::path::PathBuf;

    use super::{HeldDir, NodeKind};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let token = crate::fs_atomic::opaque_hex_token_32().unwrap();
            let path = std::env::temp_dir().join(format!("arbitrate-held-dir-{token}"));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn reads_and_writes_follow_the_held_directory_after_rename() {
        let root = TestDir::new();
        let original = root.0.join("original");
        let moved = root.0.join("moved");
        fs::create_dir(&original).unwrap();
        fs::write(original.join("skill"), "held").unwrap();
        let handle = File::open(&original).unwrap();

        fs::rename(&original, &moved).unwrap();
        fs::create_dir(&original).unwrap();
        fs::write(original.join("skill"), "replacement").unwrap();

        let dir = HeldDir::new(&handle);
        let name = OsStr::new("skill");
        let mut content = String::new();
        dir.open(name)
            .unwrap()
            .read_to_string(&mut content)
            .unwrap();
        assert_eq!(content, "held");

        dir.write_atomic(name, b"updated").unwrap();
        assert_eq!(fs::read(moved.join(name)).unwrap(), b"updated");
        assert_eq!(fs::read(original.join(name)).unwrap(), b"replacement");
        assert_eq!(
            dir.open(name).unwrap().metadata().unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(dir.list().unwrap(), [name]);
        assert_eq!(dir.list().unwrap(), [name]);
    }

    #[test]
    fn does_not_follow_child_links_or_parent_components() {
        let root = TestDir::new();
        let outside = root.0.join("outside");
        let inside = root.0.join("inside");
        fs::create_dir(&outside).unwrap();
        fs::create_dir(&inside).unwrap();
        fs::write(outside.join("keep"), b"preserved").unwrap();
        let handle = File::open(&inside).unwrap();
        let dir = HeldDir::new(&handle);
        let tree = OsStr::new("tree");
        dir.mkdir(tree, 0o700).unwrap();
        symlink(&outside, inside.join(tree).join("link")).unwrap();
        let tree_handle = dir.child(tree).unwrap();
        let tree_dir = HeldDir::new(&tree_handle);
        let link = OsStr::new("link");

        assert_eq!(tree_dir.stat(link).unwrap().kind, NodeKind::Symlink);
        assert!(tree_dir.child(link).is_err());
        assert!(tree_dir.open(link).is_err());
        assert!(tree_dir.open_lock(link, 0o600).is_err());
        let invalid = OsStr::new("../outside");
        assert_eq!(
            dir.remove(invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        dir.remove(tree).unwrap();
        assert!(!inside.join(tree).exists());
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"preserved");
    }

    #[test]
    fn exclusive_rename_preserves_both_entries_on_conflict() {
        let root = TestDir::new();
        let handle = File::open(&root.0).unwrap();
        let dir = HeldDir::new(&handle);
        let source = OsStr::new("source");
        let target = OsStr::new("target");
        dir.create_file(source, 0o600).unwrap();
        fs::write(root.0.join(target), b"existing").unwrap();

        assert_eq!(
            dir.rename_exclusive(source, target).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(root.0.join(source).exists());
        assert_eq!(fs::read(root.0.join(target)).unwrap(), b"existing");
    }

    #[test]
    fn reopening_a_lock_preserves_its_contents() {
        let root = TestDir::new();
        let handle = File::open(&root.0).unwrap();
        let dir = HeldDir::new(&handle);
        let name = OsStr::new("lock");
        dir.open_lock(name, 0o600).unwrap();
        fs::write(root.0.join(name), b"lock contents").unwrap();

        let mut content = Vec::new();
        dir.open_lock(name, 0o600)
            .unwrap()
            .read_to_end(&mut content)
            .unwrap();
        assert_eq!(content, b"lock contents");
    }
}
