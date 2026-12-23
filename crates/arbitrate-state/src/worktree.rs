//! Durable provenance is separate from the checkout. Lock files outlive records.
use crate::atomic::{ensure_dir_0700, write_atomic_0600};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub schema_version: u32,
    pub id: String,
    pub project: PathBuf,
    pub common: PathBuf,
    pub branch: String,
    pub automatic: bool,
    pub base: String,
    pub pinned: bool,
    pub exiting: bool,
}

#[derive(Debug)]
pub struct Lease {
    file: File,
    record: PathBuf,
    id: String,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
fn regular(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => Err(invalid("not a regular worktree management file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

impl Lease {
    /// A new ID requires a fresh lock file. Existing IDs always reuse the same inode.
    pub fn acquire(dir: &Path, id: &str, new: bool) -> io::Result<Option<Self>> {
        Self::open(dir, id, new, false)
    }
    pub fn rescue(dir: &Path, key: &str, shared: bool) -> io::Result<Option<Self>> {
        Self::open(dir, key, false, shared)
    }
    fn open(dir: &Path, id: &str, new: bool, shared: bool) -> io::Result<Option<Self>> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(invalid("invalid worktree lock id"));
        }
        ensure_dir_0700(dir)?;
        if !fs::symlink_metadata(dir)?.is_dir() {
            return Err(invalid("invalid worktree management directory"));
        }
        let path = dir.join(format!("{id}.lock"));
        let record = dir.join(format!("{id}.json"));
        if (regular(&path)? || regular(&record)?) && new {
            return Ok(None);
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).create_new(new);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = match opts.open(path) {
            Err(e) if new && e.kind() == io::ErrorKind::AlreadyExists => return Ok(None),
            other => other?,
        };
        let locked = if shared {
            file.try_lock_shared()
        } else {
            file.try_lock()
        };
        match locked {
            Ok(()) => Ok(Some(Self {
                file,
                record,
                id: id.into(),
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }
    fn validate(&self, record: &Record) -> io::Result<()> {
        if record.schema_version != 1
            || record.id != self.id
            || !record.common.is_absolute()
            || !record.project.is_absolute()
            || record.branch.is_empty()
            || !matches!(record.base.len(), 40 | 64)
            || !record.base.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid("invalid or unsupported worktree record"));
        }
        Ok(())
    }
    pub fn load(&self) -> io::Result<Record> {
        regular(&self.record)?;
        let record = serde_json::from_slice(&fs::read(&self.record)?)?;
        self.validate(&record)?;
        Ok(record)
    }
    pub fn save(&self, record: &Record) -> io::Result<()> {
        self.validate(record)?;
        regular(&self.record)?;
        write_atomic_0600(&self.record, &serde_json::to_vec(record)?)
    }
    pub fn remove(&self) -> io::Result<()> {
        regular(&self.record)?;
        fs::remove_file(&self.record)
    }
}
