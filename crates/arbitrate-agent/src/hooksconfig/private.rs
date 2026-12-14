use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Component, Path};

use arbitrate_state::atomic;

pub(super) fn ensure_parent(path: &Path) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    if parent.components().next_back() == Some(Component::ParentDir)
        || fs::symlink_metadata(parent).is_ok_and(|info| info.is_symlink())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid private data directory",
        ));
    }
    atomic::ensure_dir_0700(parent)
}

pub(super) fn open_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if fs::symlink_metadata(path).is_ok_and(|info| !info.is_file()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid private data file",
        ));
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(file)
}
