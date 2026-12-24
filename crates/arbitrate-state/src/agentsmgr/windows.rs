use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::path::{Component, Path, PathBuf};

use super::changed_directory;
use crate::fs_atomic::windows_file_identity;

const FILE_SHARE_READ_WRITE: u32 = 0x3;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const DELETE: u32 = 0x10000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;

pub(super) struct Directory {
    path: PathBuf,
    anchors: Vec<File>,
}

impl Directory {
    pub(super) fn open(path: &Path, create: bool, _private: bool) -> io::Result<Self> {
        let mut anchors = Vec::new();
        let mut prefix = PathBuf::new();
        if !path.is_absolute() {
            return Err(changed_directory());
        }
        for component in path.components() {
            prefix.push(component.as_os_str());
            match component {
                Component::Prefix(_) | Component::RootDir => continue,
                Component::Normal(_) => {}
                _ => return Err(changed_directory()),
            }
            let file = match open_directory(&prefix) {
                Ok(file) => file,
                Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                    if let Err(error) = fs::create_dir(&prefix)
                        && error.kind() != io::ErrorKind::AlreadyExists
                    {
                        return Err(error);
                    }
                    open_directory(&prefix)?
                }
                Err(error) => return Err(error),
            };
            // Keep each directory open without FILE_SHARE_DELETE until the operation completes.
            anchors.push(file);
        }
        if anchors.is_empty() {
            return Err(changed_directory());
        }
        Ok(Self {
            path: path.to_owned(),
            anchors,
        })
    }

    pub(super) fn check_current(&self) -> io::Result<()> {
        let file = self.anchors.last().expect("scope has a directory handle");
        if directory_identity(&self.path)? == Some(windows_file_identity(file)?) {
            Ok(())
        } else {
            Err(changed_directory())
        }
    }

    pub(super) fn create_temp(&self, name: &str, _private: bool) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(self.path.join(name))
    }

    pub(super) fn publish(&self, temp: &str, target: &str) -> io::Result<()> {
        fs::hard_link(self.path.join(temp), self.path.join(target))
    }

    pub(super) fn remove(&self, name: &str) -> io::Result<()> {
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES | DELETE)
            .share_mode(FILE_SHARE_READ_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.path.join(name))?;
        let meta = file.metadata()?;
        if !(meta.is_file() || is_reparse_point(&meta)) {
            return Err(io::Error::other(
                "agent definition is not a file or symbolic link",
            ));
        }

        const FILE_DISPOSITION_INFO: i32 = 4;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetFileInformationByHandle(
                file: RawHandle,
                class: i32,
                buffer: *const u8,
                size: u32,
            ) -> i32;
        }
        let delete_file = 1u8;
        // SAFETY: file was opened with DELETE access and the input is a Win32 BOOLEAN.
        if unsafe {
            SetFileInformationByHandle(file.as_raw_handle(), FILE_DISPOSITION_INFO, &delete_file, 1)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn remove_temp(&self, name: &str) -> io::Result<()> {
        fs::remove_file(self.path.join(name))
    }
}

pub(super) fn directory_identity(path: &Path) -> io::Result<Option<(u64, u64)>> {
    let file = match OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
    {
        Ok(file) => file,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if file.metadata()?.is_dir() {
        windows_file_identity(&file).map(Some)
    } else {
        Ok(None)
    }
}

fn open_directory(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.is_dir() && !is_reparse_point(&metadata) {
        Ok(file)
    } else {
        Err(changed_directory())
    }
}

fn is_reparse_point(metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}
