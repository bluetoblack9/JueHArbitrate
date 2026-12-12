//! Read-only binding of the physical installation path and its existing components.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use arbitrate_core::paths::{ROOT_DIR_NAME, canonical_project_root};

#[cfg(unix)]
use super::held_dir::HeldDir;
use super::{SkillMgrError, io_at, is_link, require_skill_name};

/// The actual destination approved by the caller, with handles to existing parents.
pub struct PreparedInstallTarget {
    path: PathBuf,
    original_anchor: PathBuf,
    physical_anchor: PathBuf,
    directories: Vec<Directory>,
    missing: Vec<OsString>,
    initial_target: Option<NodeId>,
    project: bool,
}

struct Directory {
    path: PathBuf,
    _held: File,
    identity: NodeId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct NodeId(pub(super) u64, pub(super) u64);

/// Resolves an installation destination without creating directories, locks or intent files.
/// `base` is the explicit canonical project CWD or the configured user skills directory.
pub fn prepare_install_target(
    name: &str,
    project: bool,
    base: &Path,
) -> Result<PreparedInstallTarget, SkillMgrError> {
    require_skill_name(name)?;
    let base = std::path::absolute(base).map_err(|err| io_at(base, err))?;
    let mut original_anchor = base.as_path();
    let mut missing = Vec::new();
    let physical = loop {
        match canonical_project_root(original_anchor) {
            Ok(physical) => break physical,
            Err(err) if err.kind() == io::ErrorKind::NotFound && !project => {
                let name = original_anchor
                    .file_name()
                    .ok_or_else(|| io_at(original_anchor, io::Error::from(err.kind())))?;
                missing.push(name.to_owned());
                original_anchor = original_anchor.parent().expect("path with filename");
            }
            Err(err) => return Err(io_at(original_anchor, err)),
        }
    };
    let mut directories = Vec::new();
    for path in physical.ancestors().collect::<Vec<_>>().into_iter().rev() {
        directories.push(Directory::open(path, false)?);
    }
    missing.reverse();
    if project {
        missing.extend([ROOT_DIR_NAME.into(), "skills".into()]);
    }
    let mut parent = physical.clone();
    let mut tail = Vec::new();
    for part in missing {
        parent.push(&part);
        if tail.is_empty() && fs::symlink_metadata(&parent).is_ok() {
            directories.push(Directory::open(&parent, false)?);
        } else {
            tail.push(part);
        }
    }
    let path = parent.join(name);
    let initial_target = node_id_optional(&path)?;
    let binding = PreparedInstallTarget {
        path,
        original_anchor: original_anchor.to_owned(),
        physical_anchor: physical,
        directories,
        missing: tail,
        initial_target,
        project,
    };
    binding.verify()?;
    Ok(binding)
}

impl PreparedInstallTarget {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn project(&self) -> bool {
        self.project
    }

    pub(super) fn verify(&self) -> Result<(), SkillMgrError> {
        self.verify_parents()?;
        if self.current_target_id()? != self.initial_target {
            return Err(self.changed());
        }
        Ok(())
    }

    fn current_target_id(&self) -> Result<Option<NodeId>, SkillMgrError> {
        #[cfg(unix)]
        if self.missing.is_empty() {
            let name = self.path.file_name().expect("validated skill name");
            return match HeldDir::new(self.parent_file()).stat(name) {
                Ok(node) => Ok(Some(NodeId(node.dev, node.ino))),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(io_at(&self.path, error)),
            };
        }
        node_id_optional(&self.path)
    }

    #[cfg(unix)]
    pub(super) fn parent_file(&self) -> &File {
        &self.directories.last().expect("physical directory")._held
    }

    pub(super) fn verify_parents(&self) -> Result<(), SkillMgrError> {
        let actual = canonical_project_root(&self.original_anchor).map_err(|_| self.changed())?;
        if actual != self.physical_anchor {
            return Err(self.changed());
        }
        for dir in &self.directories {
            if Directory::open(&dir.path, false)
                .map(|current| current.identity)
                .ok()
                != Some(dir.identity)
            {
                return Err(self.changed());
            }
        }
        let mut parent = self
            .directories
            .last()
            .expect("physical directory")
            .path
            .clone();
        for part in &self.missing {
            parent.push(part);
            match fs::symlink_metadata(&parent) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                _ => return Err(self.changed()),
            }
        }
        Ok(())
    }

    pub(super) fn materialize(
        &mut self,
        mut gate: impl FnMut() -> Result<(), SkillMgrError>,
    ) -> Result<(), SkillMgrError> {
        self.verify()?;
        // Windows can hold directories open without delete sharing for the transaction.
        #[cfg(windows)]
        for dir in &mut self.directories {
            let pinned = Directory::open(&dir.path, true)?;
            if pinned.identity != dir.identity {
                return Err(SkillMgrError::TargetChanged(self.path.clone()));
            }
            *dir = pinned;
        }
        while let Some(part) = self.missing.first() {
            gate()?;
            self.verify_parents()?;
            let path = self
                .directories
                .last()
                .expect("physical directory")
                .path
                .join(part);
            let opened = self.materialize_child(part, path)?;
            self.directories.push(opened);
            self.missing.remove(0);
        }
        self.verify()
    }

    #[cfg(unix)]
    fn materialize_child(
        &self,
        part: &std::ffi::OsStr,
        path: PathBuf,
    ) -> Result<Directory, SkillMgrError> {
        let parent = HeldDir::new(self.parent_file());
        parent
            .mkdir(part, if self.project { 0o777 } else { 0o700 })
            .map_err(|error| io_at(&path, error))?;
        let file = parent.child(part).map_err(|error| io_at(&path, error))?;
        let metadata = file.metadata().map_err(|error| io_at(&path, error))?;
        let identity = identity(&file, &metadata).map_err(|error| io_at(&path, error))?;
        Ok(Directory {
            path,
            _held: file,
            identity,
        })
    }

    #[cfg(not(unix))]
    fn materialize_child(
        &self,
        part: &std::ffi::OsStr,
        path: PathBuf,
    ) -> Result<Directory, SkillMgrError> {
        debug_assert_eq!(path.file_name(), Some(part));
        fs::create_dir(&path).map_err(|err| io_at(&path, err))?;
        Directory::open(&path, true)
    }

    pub(super) fn changed(&self) -> SkillMgrError {
        SkillMgrError::TargetChanged(self.path.clone())
    }
}

impl Directory {
    fn open(path: &Path, pin: bool) -> Result<Self, SkillMgrError> {
        let open = || -> io::Result<Self> {
            let mut opts = OpenOptions::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                let _ = pin;
                opts.read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                opts.access_mode(0x80)
                    .custom_flags(crate::assets::FILE_FLAG_OPEN_REPARSE_POINT | 0x02000000);
                if pin {
                    opts.share_mode(0x1 | 0x2);
                }
            }
            let file = opts.open(path)?;
            let metadata = file.metadata()?;
            if !metadata.is_dir() || is_link(&metadata) {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "invalid skill directory",
                ));
            }
            let identity = identity(&file, &metadata)?;
            Ok(Self {
                path: path.to_owned(),
                _held: file,
                identity,
            })
        };
        open().map_err(|err| io_at(path, err))
    }
}

pub(super) fn node_id_optional(path: &Path) -> Result<Option<NodeId>, SkillMgrError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_at(path, err)),
    };
    #[cfg(unix)]
    let result = Ok(unix_id(&metadata));
    #[cfg(windows)]
    let result = {
        use std::os::windows::fs::OpenOptionsExt;
        let _ = metadata;
        OpenOptions::new()
            .access_mode(0x80)
            .custom_flags(crate::assets::FILE_FLAG_OPEN_REPARSE_POINT | 0x02000000)
            .open(path)
            .and_then(|file| identity(&file, &file.metadata()?))
    };
    result.map(Some).map_err(|err| io_at(path, err))
}

#[cfg(unix)]
fn unix_id(metadata: &fs::Metadata) -> NodeId {
    use std::os::unix::fs::MetadataExt;
    NodeId(metadata.dev(), metadata.ino())
}

#[cfg(unix)]
fn identity(_: &File, metadata: &fs::Metadata) -> io::Result<NodeId> {
    Ok(unix_id(metadata))
}

#[cfg(windows)]
fn identity(file: &File, _: &fs::Metadata) -> io::Result<NodeId> {
    let (volume, index) = crate::fs_atomic::windows_file_identity(file)?;
    Ok(NodeId(volume, index))
}
