use std::ffi::OsStr;
use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::{
    HeldDir, MAX_ARCHIVE_EXTRACTED_BYTES, MAX_PACKAGE_FILES, NodeKind, SkillMgrError, io_at,
};

pub(super) fn copy_verified(
    source: &Path,
    dest_parent: HeldDir<'_>,
    destination: &Path,
    private: bool,
    opened: &mut Option<File>,
) -> Result<String, SkillMgrError> {
    let source_dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(source)
        .map_err(|err| io_at(source, err))?;
    let name = destination
        .file_name()
        .ok_or_else(|| unsafe_path(destination))?;
    let dest_dir = create_dir(&dest_parent, name, destination, private)?;
    let dest_dir = opened.insert(dest_dir);
    let meta = dest_dir.metadata().map_err(|err| io_at(destination, err))?;
    let mut copy = PackageCopy {
        private,
        files: 0,
        remaining: MAX_ARCHIVE_EXTRACTED_BYTES,
        destination: (meta.dev(), meta.ino()),
    };
    copy.directory(
        &HeldDir::new(&source_dir),
        &HeldDir::new(dest_dir),
        source,
        destination,
    )?;
    digest_directory(dest_dir, destination)
}

struct PackageCopy {
    private: bool,
    files: usize,
    remaining: u64,
    destination: (u64, u64),
}

impl PackageCopy {
    fn directory(
        &mut self,
        source: &HeldDir<'_>,
        destination: &HeldDir<'_>,
        source_path: &Path,
        dest_path: &Path,
    ) -> Result<(), SkillMgrError> {
        for name in source.list().map_err(|err| io_at(source_path, err))? {
            let from = source_path.join(&name);
            let to = dest_path.join(&name);
            let node = source.stat(&name).map_err(|err| io_at(&from, err))?;
            if (node.dev, node.ino) == self.destination {
                return Err(unsafe_path(&from));
            }
            match node.kind {
                NodeKind::Directory if name == ".git" => {}
                NodeKind::Directory => {
                    let child = source.child(&name).map_err(|err| io_at(&from, err))?;
                    let target = create_dir(destination, &name, &to, self.private)?;
                    self.directory(&HeldDir::new(&child), &HeldDir::new(&target), &from, &to)?;
                }
                NodeKind::File => {
                    if self.files >= MAX_PACKAGE_FILES {
                        return Err(file_limit());
                    }
                    self.files += 1;
                    let input = source.open(&name).map_err(|err| io_at(&from, err))?;
                    let mode = if self.private { 0o600 } else { 0o644 };
                    let mut output = destination
                        .create_file(&name, mode)
                        .map_err(|err| io_at(&to, err))?;
                    let copied = io::copy(&mut input.take(self.remaining + 1), &mut output)
                        .map_err(|err| io_at(&to, err))?;
                    if copied > self.remaining {
                        return Err(byte_limit());
                    }
                    self.remaining -= copied;
                    if self.private {
                        output
                            .set_permissions(Permissions::from_mode(0o600))
                            .map_err(|err| io_at(&to, err))?;
                    }
                }
                NodeKind::Symlink | NodeKind::Other => return Err(unsafe_path(&from)),
            }
        }
        Ok(())
    }
}

fn create_dir(
    parent: &HeldDir<'_>,
    name: &OsStr,
    path: &Path,
    private: bool,
) -> Result<File, SkillMgrError> {
    let mode = if private { 0o700 } else { 0o755 };
    parent.mkdir(name, mode).map_err(|err| io_at(path, err))?;
    let directory = parent.child(name).map_err(|err| io_at(path, err))?;
    if private {
        directory
            .set_permissions(Permissions::from_mode(0o700))
            .map_err(|err| io_at(path, err))?;
    }
    Ok(directory)
}

fn digest_directory(root: &File, destination: &Path) -> Result<String, SkillMgrError> {
    let mut files = Vec::new();
    collect_files(&HeldDir::new(root), destination, Path::new(""), &mut files)?;
    files.sort_unstable();

    let mut remaining = MAX_ARCHIVE_EXTRACTED_BYTES;
    let mut digest = Sha256::new();
    let mut data = Vec::new();
    for relative in files {
        let relative_path = Path::new(&relative);
        let path = destination.join(relative_path);
        let file = open_relative(root, relative_path).map_err(|err| io_at(&path, err))?;
        data.clear();
        file.take(remaining + 1)
            .read_to_end(&mut data)
            .map_err(|err| io_at(&path, err))?;
        let size = data.len() as u64;
        if size > remaining {
            return Err(byte_limit());
        }
        remaining -= size;
        digest.update((relative.len() as u64).to_le_bytes());
        digest.update(relative.as_bytes());
        digest.update(size.to_le_bytes());
        digest.update(&data);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn collect_files(
    directory: &HeldDir<'_>,
    root: &Path,
    relative: &Path,
    files: &mut Vec<String>,
) -> Result<(), SkillMgrError> {
    let path = root.join(relative);
    for name in directory.list().map_err(|err| io_at(&path, err))? {
        let relative = relative.join(&name);
        let entry = root.join(&relative);
        match directory
            .stat(&name)
            .map_err(|err| io_at(&entry, err))?
            .kind
        {
            NodeKind::Directory => {
                let child = directory.child(&name).map_err(|err| io_at(&entry, err))?;
                collect_files(&HeldDir::new(&child), root, &relative, files)?;
            }
            NodeKind::File => {
                if files.len() >= MAX_PACKAGE_FILES {
                    return Err(file_limit());
                }
                let text = relative.to_str().ok_or_else(|| unsafe_path(&entry))?;
                files.push(text.to_owned());
            }
            NodeKind::Symlink | NodeKind::Other => return Err(unsafe_path(&entry)),
        }
    }
    Ok(())
}

fn open_relative(root: &File, relative: &Path) -> io::Result<File> {
    let mut components = relative.components();
    let name = components.next_back().expect("relative file name");
    let mut directory = root.try_clone()?;
    for part in components {
        directory = HeldDir::new(&directory).child(part.as_os_str())?;
    }
    HeldDir::new(&directory).open(name.as_os_str())
}

fn unsafe_path(path: &Path) -> SkillMgrError {
    SkillMgrError::UnsafeArchivePath(path.to_string_lossy().into_owned())
}

fn file_limit() -> SkillMgrError {
    SkillMgrError::ArchiveLimitExceeded(format!("more than {MAX_PACKAGE_FILES} regular files"))
}

fn byte_limit() -> SkillMgrError {
    SkillMgrError::ArchiveLimitExceeded(format!(
        "more than {MAX_ARCHIVE_EXTRACTED_BYTES} extracted bytes"
    ))
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    use super::super::package_digest;
    use super::{HeldDir, SkillMgrError, copy_verified};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let token = crate::fs_atomic::opaque_hex_token_32().unwrap();
            let path = std::env::temp_dir().join(format!("arbitrate-held-copy-{token}"));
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
    fn copy_hashes_the_payload_under_the_held_parent() {
        let root = TestDir::new();
        let source = root.0.join("source");
        fs::create_dir_all(source.join("assets/empty")).unwrap();
        fs::create_dir(source.join(".git")).unwrap();
        fs::write(source.join(".git/ignored"), b"metadata").unwrap();
        fs::write(source.join("assets/data"), b"data").unwrap();
        fs::write(source.join("assets.txt"), b"asset list").unwrap();

        let parent = root.0.join("parent");
        let moved = root.0.join("moved");
        fs::create_dir(&parent).unwrap();
        let directory = File::open(&parent).unwrap();
        fs::rename(&parent, &moved).unwrap();
        fs::create_dir(&parent).unwrap();
        let digest = copy_verified(
            &source,
            HeldDir::new(&directory),
            &parent.join("new"),
            true,
            &mut None,
        )
        .unwrap();

        let destination = moved.join("new");
        let (names, expected) = package_digest(&destination).unwrap();
        assert_eq!(digest, expected);
        assert_eq!(names, ["assets.txt", "assets/data"]);
        assert!(destination.join("assets/empty").is_dir());
        assert!(!destination.join(".git").exists());
        assert!(!parent.join("new").exists());
    }

    #[test]
    fn copy_rejects_a_symlink_in_the_source_tree() {
        let root = TestDir::new();
        let source = root.0.join("source");
        let target = root.0.join("target");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(root.0.join("outside"), b"outside").unwrap();
        symlink(root.0.join("outside"), source.join("link")).unwrap();

        let directory = File::open(&target).unwrap();
        assert!(matches!(
            copy_verified(
                &source,
                HeldDir::new(&directory),
                &target.join("new"),
                false,
                &mut None,
            ),
            Err(SkillMgrError::UnsafeArchivePath(_))
        ));
        assert!(!target.join("new/link").exists());
    }

    #[test]
    fn copy_rejects_a_destination_inside_the_source_tree() {
        let root = TestDir::new();
        let source = root.0.join("source");
        let parent = source.join("nested");
        fs::create_dir_all(&parent).unwrap();
        let directory = File::open(&parent).unwrap();

        assert!(matches!(
            copy_verified(
                &source,
                HeldDir::new(&directory),
                &parent.join("new"),
                true,
                &mut None
            ),
            Err(SkillMgrError::UnsafeArchivePath(_))
        ));
    }
}
