use std::ffi::OsStr;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use arbitrate_core::paths::{ROOT_DIR_NAME, normalize_canonical_path};

use super::{CheckpointError, CheckpointManager, ZERO_SHA, is_link};
use crate::fs_atomic::sha256_hex;

pub(super) enum TargetPath {
    Workspace(PathBuf),
    Outside,
    Metadata,
}

pub(super) struct VerifiedTarget {
    pub(super) path: PathBuf,
    pub(super) key: String,
    parents: Vec<(PathBuf, FileIdentity)>,
    file: Option<IdentifiedFile>,
}

#[derive(PartialEq, Eq)]
pub(super) struct ObservedFile {
    pub(super) bytes: Option<Vec<u8>>,
    pub(super) mode: Option<u32>,
}

pub(super) enum PublishError {
    NotPublished(CheckpointError),
    Ambiguous(CheckpointError),
}

impl PublishError {
    pub(super) fn into_error(self) -> CheckpointError {
        match self {
            Self::NotPublished(error) | Self::Ambiguous(error) => error,
        }
    }
}

impl ObservedFile {
    pub(super) fn sha(&self) -> String {
        self.bytes
            .as_deref()
            .map_or_else(|| ZERO_SHA.to_owned(), sha256_hex)
    }
}

struct IdentifiedFile {
    id: FileIdentity,
    // Holding the original file open prevents reuse of its identity after external removal.
    handle: File,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    volume: u64,
    index: u64,
}

impl CheckpointManager {
    pub(super) fn classify_target(&self, path: &Path) -> Result<TargetPath, CheckpointError> {
        let invalid = || CheckpointError::InvalidTarget(path.to_owned());
        if !path.is_absolute() && path.has_root() {
            return Err(invalid());
        }
        let absolute = lexical_absolute(&self.cfg.cwd.join(path)).ok_or_else(invalid)?;
        let relative = match absolute.strip_prefix(self.project_abs()) {
            Ok(relative) => relative,
            Err(_) => return Ok(TargetPath::Outside),
        };
        if relative.components().any(|component| match component {
            Component::Normal(name) => is_metadata(name),
            _ => false,
        }) {
            return Ok(TargetPath::Metadata);
        }
        if relative.as_os_str().is_empty()
            || path_has_trailing_separator(path)
            || relative.components().any(|component| match component {
                Component::Normal(name) => !valid_component(name),
                _ => true,
            })
        {
            return Err(invalid());
        }
        Ok(TargetPath::Workspace(absolute))
    }

    pub(super) fn indexed_target_path(&self, key: &str) -> Result<PathBuf, CheckpointError> {
        let path = Path::new(key);
        if path.is_absolute()
            && let TargetPath::Workspace(absolute) = self.classify_target(path)?
            && absolute.to_str() == Some(key)
        {
            return Ok(absolute);
        }
        Err(CheckpointError::InvalidTarget(path.to_owned()))
    }

    pub(super) fn verify_target(&self, path: &Path) -> Result<VerifiedTarget, CheckpointError> {
        let TargetPath::Workspace(absolute) = self.classify_target(path)? else {
            return Err(CheckpointError::InvalidTarget(path.to_owned()));
        };

        // Check each component before opening children, including the configured project directory.
        let mut parent = self.project_abs().to_owned();
        let mut parents = vec![(parent.clone(), identify_directory(&parent, &absolute)?)];
        let relative = absolute
            .strip_prefix(&parent)
            .expect("classified project target");
        if let Some(relative_parent) = relative.parent() {
            for component in relative_parent.components() {
                parent.push(component);
                parents.push((parent.clone(), identify_directory(&parent, &absolute)?));
            }
        }
        let physical = physical_path(&absolute, &parent)?;
        if !matches!(self.classify_target(&physical)?, TargetPath::Workspace(_)) {
            return Err(CheckpointError::InvalidTarget(absolute));
        }
        let key = physical
            .to_str()
            .ok_or_else(|| CheckpointError::InvalidTarget(physical.clone()))?
            .to_owned();
        let current = open_file(&physical)?;
        let target = VerifiedTarget {
            path: physical,
            key,
            parents,
            file: current,
        };
        target.revalidate()?;
        Ok(target)
    }
}

impl VerifiedTarget {
    pub(super) fn read(&self) -> Result<ObservedFile, CheckpointError> {
        self.read_with_limit(None)
    }

    pub(super) fn read_with_limit(
        &self,
        limit: Option<usize>,
    ) -> Result<ObservedFile, CheckpointError> {
        self.revalidate_parents()?;
        let mut current = open_file(&self.path)?;
        self.require_file(current.as_ref())?;
        let (bytes, mode) = match &mut current {
            Some(file) => {
                let mode = file_mode(&file.handle.metadata()?);
                let mut bytes = Vec::new();
                if let Some(limit) = limit {
                    (&mut file.handle)
                        .take(limit.saturating_add(1) as u64)
                        .read_to_end(&mut bytes)?;
                    if bytes.len() > limit {
                        return Err(CheckpointError::ExternalModification {
                            path: self.path.clone(),
                            op: "snapshot size verification",
                        });
                    }
                } else {
                    file.handle.read_to_end(&mut bytes)?;
                }
                (Some(bytes), mode)
            }
            None => (None, None),
        };
        self.revalidate()?;
        Ok(ObservedFile { bytes, mode })
    }

    pub(super) fn verify_binding(
        &self,
        parent: &File,
        existing: Option<&File>,
    ) -> Result<(), CheckpointError> {
        let meta = parent.metadata()?;
        if !meta.is_dir()
            || self.parents.last().map(|(_, id)| *id) != Some(file_identity(parent, &meta)?)
        {
            return Err(CheckpointError::InvalidTarget(self.path.clone()));
        }
        let expected = existing
            .map(|file| file_identity(file, &file.metadata()?))
            .transpose()?;
        if self.file.as_ref().map(|file| file.id) != expected {
            return Err(CheckpointError::InvalidTarget(self.path.clone()));
        }
        self.revalidate()
    }

    pub(super) fn bind_created(&mut self, file: &File) -> Result<(), CheckpointError> {
        self.revalidate_parents()?;
        let meta = file.metadata()?;
        if self.file.is_some() || !meta.is_file() {
            return Err(CheckpointError::InvalidSnapshot);
        }
        let identity = file_identity(file, &meta)?;
        let actual = open_file(&self.path)?;
        if actual.as_ref().map(|current| current.id) != Some(identity) {
            return Err(CheckpointError::InvalidTarget(self.path.clone()));
        }
        self.file = actual;
        self.revalidate()
    }

    pub(super) fn revalidate(&self) -> Result<(), CheckpointError> {
        self.revalidate_parents()?;
        self.require_file(open_file(&self.path)?.as_ref())
    }

    pub(super) fn release_file(&mut self) {
        self.file = None;
    }

    pub(super) fn revalidate_parents(&self) -> Result<(), CheckpointError> {
        for (path, id) in &self.parents {
            if identify_directory(path, &self.path)? != *id {
                return Err(CheckpointError::InvalidTarget(self.path.clone()));
            }
        }
        Ok(())
    }

    fn require_file(&self, actual: Option<&IdentifiedFile>) -> Result<(), CheckpointError> {
        if self.file.as_ref().map(|file| file.id) == actual.map(|file| file.id) {
            return Ok(());
        }
        Err(CheckpointError::InvalidTarget(self.path.clone()))
    }

    pub(super) fn publish_replacement(
        &mut self,
        prepared: crate::fs_atomic::PreparedWorkspaceFile,
    ) -> Result<(), PublishError> {
        let replacement = open_file(prepared.path())
            .map_err(PublishError::NotPublished)?
            .ok_or_else(|| {
                PublishError::NotPublished(CheckpointError::InvalidTarget(self.path.clone()))
            })?;
        self.revalidate().map_err(PublishError::NotPublished)?;
        prepared
            .publish()
            .map_err(|err| PublishError::Ambiguous(CheckpointError::Io(err)))?;
        self.file = Some(replacement);
        self.revalidate().map_err(PublishError::Ambiguous)
    }
}

fn lexical_absolute(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    if !path.is_absolute() {
        return None;
    }
    let path = normalize_canonical_path(path);
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
            Component::CurDir => {}
            other => normalized.push(other),
        }
    }
    Some(normalized)
}

fn path_has_trailing_separator(path: &Path) -> bool {
    path.as_os_str()
        .as_encoded_bytes()
        .last()
        .is_some_and(|&byte| byte == b'/' || (cfg!(windows) && byte == b'\\'))
}

fn is_metadata(name: &OsStr) -> bool {
    name.as_encoded_bytes()
        .eq_ignore_ascii_case(ROOT_DIR_NAME.as_bytes())
}

fn valid_component(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    if bytes.contains(&0) {
        return false;
    }
    #[cfg(windows)]
    {
        let Some(name) = name.to_str() else {
            return false;
        };
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ');
        let stem = stem.to_ascii_uppercase();
        let dos_device = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
        if name.ends_with(['.', ' '])
            || dos_device
            || name
                .chars()
                .any(|ch| ch < ' ' || matches!(ch, ':' | '"' | '<' | '>' | '|' | '*' | '?'))
        {
            return false;
        }
    }
    true
}

fn physical_path(path: &Path, parent: &Path) -> Result<PathBuf, CheckpointError> {
    #[cfg(windows)]
    {
        // Resolve case and short-name aliases without following a final reparse point.
        let parent = normalize_canonical_path(&fs::canonicalize(parent)?);
        let mut absolute = parent.join(path.file_name().expect("verified filename"));
        match fs::symlink_metadata(&absolute) {
            Ok(meta) if !meta.is_file() || is_link(&meta) => {
                return Err(CheckpointError::InvalidTarget(absolute));
            }
            Ok(_) => absolute = normalize_canonical_path(&fs::canonicalize(&absolute)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        Ok(absolute)
    }
    #[cfg(unix)]
    {
        // Resolve a case-insensitive filesystem alias to the spelling returned by
        // the directory entry. On case-sensitive Unix filesystems only an exact
        // lookup succeeds, so this does not fold distinct paths together.
        let canonical_parent = normalize_canonical_path(&fs::canonicalize(parent)?);
        let candidate = canonical_parent.join(path.file_name().expect("verified filename"));
        let meta = match fs::symlink_metadata(&candidate) {
            Ok(meta) if meta.is_file() && !is_link(&meta) => meta,
            Ok(_) => return Err(CheckpointError::InvalidTarget(candidate)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Err(err) => return Err(err.into()),
        };
        let physical = normalize_canonical_path(&fs::canonicalize(&candidate)?);
        let actual = fs::symlink_metadata(&physical)?;
        if !actual.is_file()
            || is_link(&actual)
            || identity_from_metadata(&actual) != identity_from_metadata(&meta)
        {
            return Err(CheckpointError::InvalidTarget(candidate));
        }
        Ok(physical)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = parent;
        Ok(path.to_owned())
    }
}

fn identify_directory(path: &Path, target: &Path) -> Result<FileIdentity, CheckpointError> {
    let invalid = || CheckpointError::InvalidTarget(target.to_owned());
    let meta = fs::symlink_metadata(path).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => invalid(),
        _ => err.into(),
    })?;
    if !meta.is_dir() || is_link(&meta) {
        return Err(invalid());
    }
    #[cfg(unix)]
    return Ok(identity_from_metadata(&meta));
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
        let directory = OpenOptions::new()
            .access_mode(0x80) // FILE_READ_ATTRIBUTES
            .custom_flags(crate::assets::FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let meta = directory.metadata()?;
        if !meta.is_dir() || is_link(&meta) {
            return Err(invalid());
        }
        Ok(file_identity(&directory, &meta)?)
    }
}

fn open_file(path: &Path) -> Result<Option<IdentifiedFile>, CheckpointError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => {}
        Ok(_) => return Err(CheckpointError::InvalidTarget(path.to_owned())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        opts.custom_flags(crate::assets::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let handle = opts.open(path)?;
    let meta = handle.metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(CheckpointError::InvalidTarget(path.to_owned()));
    }
    let id = file_identity(&handle, &meta)?;
    Ok(Some(IdentifiedFile { id, handle }))
}

#[cfg(unix)]
fn identity_from_metadata(meta: &Metadata) -> FileIdentity {
    use std::os::unix::fs::MetadataExt;

    FileIdentity {
        volume: meta.dev(),
        index: meta.ino(),
    }
}

#[cfg(unix)]
fn file_identity(_file: &File, meta: &Metadata) -> io::Result<FileIdentity> {
    Ok(identity_from_metadata(meta))
}

#[cfg(windows)]
fn file_identity(file: &File, _meta: &Metadata) -> io::Result<FileIdentity> {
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
    Ok(FileIdentity {
        volume: u64::from(out.volume),
        index: u64::from(out.index_high) << 32 | u64::from(out.index_low),
    })
}

#[cfg(unix)]
fn file_mode(meta: &Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;

    Some(meta.permissions().mode() & 0o7777)
}

#[cfg(windows)]
fn file_mode(_: &Metadata) -> Option<u32> {
    None
}
