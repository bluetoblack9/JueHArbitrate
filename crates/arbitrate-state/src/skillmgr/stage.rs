use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use arbitrate_core::paths::canonical_project_root;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::fs_atomic::{
    atomic_write_bytes, ensure_private_dir, opaque_hex_token_32, remove_entry_force,
    rename_with_retry, sha256_hex, unix_now_secs,
};
use crate::skill::{
    INSTALL_SCHEMA_VERSION, INSTALL_SIDECAR_NAME, InstallRecord, find_package_entry_file, parse,
};

use super::archive::{
    copy_tree, extract_archive, reject_reserved_metadata, safe_join_archive_path,
};
use super::manage::resolve_parent;
use super::{
    BODY_PREVIEW_CHARS, CommitOptions, GitFetchRequest, InstallResult, MAX_ARCHIVE_EXTRACTED_BYTES,
    MAX_PACKAGE_FILES, STAGING_DIR_PREFIX, SkillMgrError, SourceType, StageOptions, StagePreview,
    detect_source_type, io_at, is_link, require_skill_name, split_ref_fragment,
};

const INTENT_SCHEMA_VERSION: u32 = 1;

#[derive(Default)]
pub struct StageStore {
    entries: Mutex<BTreeMap<String, StagedPackage>>,
}

struct StagedPackage {
    directory: StageDir,
    record: StagedRecord,
    reserved: bool,
}

#[derive(Clone)]
struct StagedRecord {
    preview: StagePreview,
    normalized_source: String,
    package: PathBuf,
    warnings: Vec<String>,
}

struct StageDir(PathBuf);

impl StageDir {
    fn new() -> Result<Self, SkillMgrError> {
        let base = std::env::temp_dir();
        loop {
            let root = base.join(format!("{STAGING_DIR_PREFIX}{}", opaque_hex_token_32()?));
            match make_directory(&root, true) {
                Ok(()) => return Ok(Self(root)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(io_at(&root, err)),
            }
        }
    }
}

impl Drop for StageDir {
    fn drop(&mut self) {
        let _ = remove_entry_force(&self.0);
    }
}

struct Reservation<'a> {
    store: &'a StageStore,
    id: &'a str,
    record: StagedRecord,
}

impl Reservation<'_> {
    fn consume(&self) -> Option<StagedPackage> {
        self.store.entries.lock().unwrap().remove(self.id)
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if let Some(stage) = self.store.entries.lock().unwrap().get_mut(self.id) {
            stage.reserved = false;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PublishStep {
    Copy,
    WriteRecord,
    Publish,
    Rollback,
    CleanBackup,
}

impl StageStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stage(&self, opts: &StageOptions) -> Result<StagePreview, SkillMgrError> {
        if let Some(name) = &opts.name {
            require_skill_name(name)?;
        }
        let source = opts.source.trim();
        if source.is_empty() {
            return Err(SkillMgrError::InvalidInput(
                "skill source is required".into(),
            ));
        }
        let source_type = match opts.source_type {
            SourceType::Auto => detect_source_type(source),
            source_type => source_type,
        };
        let archive = if source_type == SourceType::Https {
            Some(download_archive(source, opts)?)
        } else {
            None
        };

        let directory = StageDir::new()?;
        let package = directory.0.join("pkg");
        let (normalized_source, resolved_commit) = match source_type {
            SourceType::Local => (stage_local(source, &package)?, None),
            SourceType::Git => {
                let commit = stage_git(source, opts, &directory.0, &package)?;
                (source.to_owned(), (!commit.is_empty()).then_some(commit))
            }
            SourceType::Https => {
                make_directory(&package, true).map_err(|err| io_at(&package, err))?;
                extract_archive(
                    source,
                    archive.as_deref().expect("archive source downloaded"),
                    &directory.0,
                    &package,
                )?;
                (source.to_owned(), None)
            }
            SourceType::Auto => unreachable!("source type already resolved"),
        };
        reject_reserved_metadata(&package)?;
        let (entry, warning) =
            find_package_entry_file(&package).map_err(|err| io_at(&package, err))?;
        let entry =
            entry.ok_or_else(|| SkillMgrError::InvalidSkill("package has no SKILL.md".into()))?;
        let document = read_regular_file(&entry, MAX_ARCHIVE_EXTRACTED_BYTES)?;
        let skill = parse(&document, &entry.to_string_lossy())
            .map_err(|err| SkillMgrError::InvalidSkill(err.to_string()))?;
        let name = opts.name.clone().unwrap_or(skill.name);
        require_skill_name(&name)?;

        let (files, content_digest) = package_digest(&package)?;
        let mut entries = self.entries.lock().unwrap();
        let stage_id = loop {
            let id = opaque_hex_token_32()?;
            if !entries.contains_key(&id) {
                break id;
            }
        };
        let subpath = if source_type == SourceType::Git {
            opts.subpath.clone()
        } else {
            None
        };
        let sha256 = if source_type == SourceType::Https {
            opts.sha256.clone()
        } else {
            None
        };
        let preview = StagePreview {
            stage_id: stage_id.clone(),
            name,
            description: skill.description,
            source: opts.source.clone(),
            source_type,
            subpath,
            sha256,
            resolved_commit,
            files,
            body_preview: skill.body.trim().chars().take(BODY_PREVIEW_CHARS).collect(),
            content_digest,
        };
        entries.insert(
            stage_id,
            StagedPackage {
                directory,
                record: StagedRecord {
                    preview: preview.clone(),
                    normalized_source,
                    package,
                    warnings: warning.into_iter().collect(),
                },
                reserved: false,
            },
        );
        Ok(preview)
    }

    pub fn peek(&self, stage_id: &str) -> Result<StagePreview, SkillMgrError> {
        self.entries
            .lock()
            .unwrap()
            .get(stage_id)
            .map(|stage| stage.record.preview.clone())
            .ok_or_else(|| unknown_stage(stage_id))
    }

    pub fn read_staged_file(
        &self,
        stage_id: &str,
        rel_path: &str,
    ) -> Result<Vec<u8>, SkillMgrError> {
        let entries = self.entries.lock().unwrap();
        let stage = entries
            .get(stage_id)
            .ok_or_else(|| unknown_stage(stage_id))?;
        let base = &stage.record.package;
        let path = safe_join_archive_path(base, rel_path.as_bytes())?;
        let invalid = || SkillMgrError::UnsafeArchivePath(rel_path.to_owned());
        if path == *base {
            return Err(invalid());
        }
        require_directory(base)?;
        if let Some(parent) = path.parent() {
            let mut directory = base.clone();
            for component in parent
                .strip_prefix(base)
                .expect("validated package path")
                .components()
            {
                directory.push(component);
                require_directory(&directory)?;
            }
        }
        let meta = fs::symlink_metadata(&path).map_err(|err| io_at(&path, err))?;
        if !meta.is_file() || is_link(&meta) {
            return Err(invalid());
        }
        read_regular_file(&path, MAX_ARCHIVE_EXTRACTED_BYTES)
    }

    pub fn discard(&self, stage_id: &str) -> Result<(), SkillMgrError> {
        let mut entries = self.entries.lock().unwrap();
        let stage = entries
            .get(stage_id)
            .ok_or_else(|| unknown_stage(stage_id))?;
        if stage.reserved {
            return Err(SkillMgrError::StageBusy(stage_id.to_owned()));
        }
        let stage = entries.remove(stage_id).expect("present stage");
        drop(entries);
        remove_entry_force(&stage.directory.0).map_err(|err| io_at(&stage.directory.0, err))
    }

    pub fn commit(
        &self,
        stage_id: &str,
        opts: &CommitOptions,
    ) -> Result<InstallResult, SkillMgrError> {
        if let Some(name) = &opts.expected_name {
            require_skill_name(name)?;
        }
        let preview = self.peek(stage_id)?;
        let parent = resolve_parent(
            opts.project,
            opts.project_dir.as_deref(),
            opts.user_dir.as_deref(),
        )?;
        let target = TargetLock::open(&parent, &preview.name, !opts.project, true)?;
        self.commit_locked(stage_id, opts, &target)
    }

    pub(super) fn commit_locked(
        &self,
        stage_id: &str,
        opts: &CommitOptions,
        target: &TargetLock,
    ) -> Result<InstallResult, SkillMgrError> {
        self.commit_using(stage_id, opts, target, |_| Ok(()))
    }

    fn reserve<'a>(&'a self, id: &'a str) -> Result<Reservation<'a>, SkillMgrError> {
        let mut entries = self.entries.lock().unwrap();
        let stage = entries.get_mut(id).ok_or_else(|| unknown_stage(id))?;
        if stage.reserved {
            return Err(SkillMgrError::StageBusy(id.to_owned()));
        }
        stage.reserved = true;
        Ok(Reservation {
            store: self,
            id,
            record: stage.record.clone(),
        })
    }

    fn commit_using(
        &self,
        stage_id: &str,
        opts: &CommitOptions,
        target: &TargetLock,
        mut before: impl FnMut(PublishStep) -> io::Result<()>,
    ) -> Result<InstallResult, SkillMgrError> {
        let reservation = self.reserve(stage_id)?;
        let record = &reservation.record;
        if record.preview.name != target.name {
            return Err(SkillMgrError::NameMismatch {
                expected: target.name.clone(),
                actual: record.preview.name.clone(),
            });
        }
        validate_expected(record, opts)?;
        if reject_reserved_metadata(&record.package).is_err()
            || !package_digest(&record.package)
                .is_ok_and(|(_, digest)| digest == record.preview.content_digest)
        {
            reservation.consume();
            return Err(SkillMgrError::StageDigestMismatch {
                stage_id: stage_id.to_owned(),
            });
        }
        if opts
            .expected_content_digest
            .as_ref()
            .is_some_and(|digest| digest != &record.preview.content_digest)
        {
            return Err(SkillMgrError::InvalidInput(
                "staged skill digest differs from the approved digest".into(),
            ));
        }

        target.recover()?;
        let old = symlink_metadata_optional(&target.target)?;
        if old.as_ref().is_some_and(|meta| !install_target_type(meta)) {
            return Err(SkillMgrError::InvalidInput(format!(
                "invalid skill target {}",
                target.target.display()
            )));
        }
        if old.is_some() && !opts.force {
            return Err(SkillMgrError::AlreadyExists(target.target.clone()));
        }
        let transaction = target.begin()?;
        let outcome = prepare_install(&transaction, record, opts, target.private, &mut before)
            .and_then(|()| {
                publish_install(&transaction, &target.target, old.is_some(), &mut before)
            });
        if let Err(err) = outcome {
            if matches!(err, SkillMgrError::StageDigestMismatch { .. }) {
                reservation.consume();
            }
            if !matches!(err, SkillMgrError::PublishRollback { .. }) {
                // A leftover intent lets the next operation retry cleanup if either removal fails.
                if remove_entry_force(&transaction.new).is_ok() {
                    let _ = fs::remove_file(&transaction.intent);
                }
            }
            return Err(err);
        }

        let mut warnings = record.warnings.clone();
        if let Some(staged) = reservation.consume()
            && let Err(err) = remove_entry_force(&staged.directory.0)
        {
            warnings.push(format!(
                "could not remove skill staging {}: {err}",
                staged.directory.0.display()
            ));
        }
        let cleanup = before(PublishStep::CleanBackup)
            .and_then(|()| remove_entry_force(&transaction.backup))
            .and_then(|()| fs::remove_file(&transaction.intent));
        if let Err(err) = cleanup {
            warnings.push(format!(
                "could not clean up published skill {}: {err}",
                target.target.display()
            ));
        }
        Ok(InstallResult {
            name: record.preview.name.clone(),
            dir: target.target.clone(),
            source_type: record.preview.source_type,
            warnings,
        })
    }
}

fn unknown_stage(id: &str) -> SkillMgrError {
    SkillMgrError::UnknownStageId(id.to_owned())
}

fn validate_expected(record: &StagedRecord, opts: &CommitOptions) -> Result<(), SkillMgrError> {
    if let Some(name) = &opts.expected_name {
        require_skill_name(name)?;
        if *name != record.preview.name {
            return Err(SkillMgrError::NameMismatch {
                expected: name.clone(),
                actual: record.preview.name.clone(),
            });
        }
    }
    if opts
        .expected_source
        .as_ref()
        .is_some_and(|source| source != &record.preview.source)
    {
        return Err(SkillMgrError::InvalidInput(
            "staged skill source differs from the approved source".into(),
        ));
    }
    Ok(())
}

fn download_archive(source: &str, opts: &StageOptions) -> Result<Vec<u8>, SkillMgrError> {
    let fetcher = opts
        .tarball_fetcher
        .as_ref()
        .ok_or_else(|| SkillMgrError::InvalidInput("an archive fetcher is required".into()))?;
    let bytes = fetcher.fetch(source)?;
    if let Some(expected) = &opts.sha256 {
        let actual = sha256_hex(&bytes);
        if !expected.eq_ignore_ascii_case(&actual) {
            return Err(SkillMgrError::ChecksumMismatch {
                expected: expected.clone(),
                actual,
            });
        }
    }
    Ok(bytes)
}

fn stage_local(source: &str, package: &Path) -> Result<String, SkillMgrError> {
    let source = Path::new(source);
    require_directory(source)?;
    let root = canonical_project_root(source).map_err(|err| io_at(source, err))?;
    reject_reserved_metadata(&root)?;
    copy_tree(&root, package, true)?;
    root.into_os_string()
        .into_string()
        .map_err(|_| SkillMgrError::InvalidInput("local skill path must be UTF-8".into()))
}

fn stage_git(
    source_url: &str,
    opts: &StageOptions,
    directory: &Path,
    package: &Path,
) -> Result<String, SkillMgrError> {
    let fetcher = opts
        .git_fetcher
        .as_ref()
        .ok_or_else(|| SkillMgrError::InvalidInput("a Git fetcher is required".into()))?;
    let (url, reference) = split_ref_fragment(source_url);
    if url.trim().is_empty() || reference.is_some_and(|reference| reference.trim().is_empty()) {
        return Err(SkillMgrError::InvalidInput(
            "invalid Git skill source".into(),
        ));
    }
    let checkout = directory.join("git-checkout");
    let source = match &opts.subpath {
        Some(subpath) => safe_join_archive_path(&checkout, subpath.as_bytes())?,
        None => checkout.clone(),
    };
    // The state layer applies subpath after verifying the complete checkout.
    let request = GitFetchRequest {
        url: source_url.to_owned(),
        subpath: None,
        dest_dir: checkout.clone(),
    };
    let result = fetcher.fetch_repo(&request)?;
    require_directory(&checkout)?;
    require_directory(&result.checkout_dir)?;
    let requested_root = canonical_project_root(&checkout).map_err(|err| io_at(&checkout, err))?;
    let reported_root = canonical_project_root(&result.checkout_dir)
        .map_err(|err| io_at(&result.checkout_dir, err))?;
    if requested_root != reported_root {
        return Err(SkillMgrError::InvalidInput(
            "Git fetcher did not return the requested checkout".into(),
        ));
    }
    let relative = source
        .strip_prefix(&checkout)
        .expect("validated Git checkout subpath");
    let mut part = checkout;
    for component in relative.components() {
        part.push(component);
        require_directory(&part)?;
    }
    reject_reserved_metadata(&source)?;
    copy_tree(&source, package, true)?;
    Ok(result.resolved_commit)
}

fn require_directory(path: &Path) -> Result<(), SkillMgrError> {
    let meta = fs::symlink_metadata(path).map_err(|err| io_at(path, err))?;
    if !meta.is_dir() || is_link(&meta) {
        return Err(SkillMgrError::UnsafeArchivePath(
            path.to_string_lossy().into_owned(),
        ));
    }
    Ok(())
}

fn make_directory(path: &Path, private: bool) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::DirBuilderExt;

        builder.mode(0o700);
    }
    #[cfg(not(unix))]
    let _ = (&mut builder, private);
    builder.create(path)
}

fn read_regular_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, SkillMgrError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(crate::assets::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(|err| io_at(path, err))?;
    let meta = file.metadata().map_err(|err| io_at(path, err))?;
    if !meta.is_file() || is_link(&meta) {
        return Err(SkillMgrError::UnsafeArchivePath(
            path.to_string_lossy().into_owned(),
        ));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| io_at(path, err))?;
    if bytes.len() as u64 > max_bytes {
        return Err(SkillMgrError::ArchiveLimitExceeded(format!(
            "{} exceeds remaining byte budget",
            path.display()
        )));
    }
    Ok(bytes)
}

fn package_digest(root: &Path) -> Result<(Vec<String>, String), SkillMgrError> {
    require_directory(root)?;
    let mut files = BTreeMap::new();
    collect_package_files(root, root, &mut files)?;
    let mut digest = Sha256::new();
    let mut remaining = MAX_ARCHIVE_EXTRACTED_BYTES;
    let mut names = Vec::with_capacity(files.len());
    for (relative, path) in files {
        let data = read_regular_file(&path, remaining)?;
        remaining -= data.len() as u64;
        digest.update((relative.len() as u64).to_le_bytes());
        digest.update(relative.as_bytes());
        digest.update((data.len() as u64).to_le_bytes());
        digest.update(&data);
        names.push(relative);
    }
    Ok((names, format!("{:x}", digest.finalize())))
}

fn collect_package_files(
    root: &Path,
    directory: &Path,
    files: &mut BTreeMap<String, PathBuf>,
) -> Result<(), SkillMgrError> {
    for entry in fs::read_dir(directory).map_err(|err| io_at(directory, err))? {
        let entry = entry.map_err(|err| io_at(directory, err))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|err| io_at(&path, err))?;
        if is_link(&meta) {
            return Err(SkillMgrError::UnsafeArchivePath(
                path.to_string_lossy().into_owned(),
            ));
        }
        if meta.is_dir() {
            collect_package_files(root, &path, files)?;
            continue;
        }
        if !meta.is_file() {
            return Err(SkillMgrError::UnsafeArchivePath(
                path.to_string_lossy().into_owned(),
            ));
        }
        if files.len() >= MAX_PACKAGE_FILES {
            return Err(SkillMgrError::ArchiveLimitExceeded(format!(
                "more than {MAX_PACKAGE_FILES} files"
            )));
        }
        let relative = path.strip_prefix(root).expect("package entry under root");
        let text = relative
            .components()
            .map(|part| part.as_os_str().to_str())
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| SkillMgrError::UnsafeArchivePath(path.to_string_lossy().into_owned()))?
            .join("/");
        files.insert(text, path);
    }
    Ok(())
}

pub(super) struct TargetLock {
    pub(super) target: PathBuf,
    parent: PathBuf,
    name: String,
    private: bool,
    _file: File,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallIntent {
    schema_version: u32,
    name: String,
    token: String,
}

struct TransactionPaths {
    intent: PathBuf,
    new: PathBuf,
    backup: PathBuf,
}

impl TargetLock {
    pub(super) fn open(
        parent: &Path,
        name: &str,
        private: bool,
        create: bool,
    ) -> Result<Self, SkillMgrError> {
        require_skill_name(name)?;
        match fs::metadata(parent) {
            Ok(meta) if !meta.is_dir() => {
                return Err(io_at(
                    parent,
                    io::Error::new(io::ErrorKind::NotADirectory, "invalid skill directory"),
                ));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound && !create => {
                return Err(SkillMgrError::NotFound(name.to_owned()));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if private {
                    ensure_private_dir(parent)
                } else {
                    fs::create_dir_all(parent)
                }
                .map_err(|err| io_at(parent, err))?;
            }
            Err(err) => return Err(io_at(parent, err)),
        }
        let parent = canonical_project_root(parent).map_err(|err| io_at(parent, err))?;
        if private && create {
            ensure_private_dir(&parent).map_err(|err| io_at(&parent, err))?;
        }

        let lock_path = parent.join(format!(".{name}.install.lock"));
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(if private { 0o600 } else { 0o644 })
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(crate::assets::FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options
            .open(&lock_path)
            .map_err(|err| io_at(&lock_path, err))?;
        let meta = file.metadata().map_err(|err| io_at(&lock_path, err))?;
        if !meta.is_file() || is_link(&meta) {
            return Err(io_at(
                &lock_path,
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid skill installation lock",
                ),
            ));
        }
        file.lock().map_err(|err| io_at(&lock_path, err))?;
        Ok(Self {
            target: parent.join(name),
            parent,
            name: name.to_owned(),
            private,
            _file: file,
        })
    }

    fn intent_path(&self) -> PathBuf {
        self.parent.join(format!(
            ".{}{}",
            self.name,
            super::manage::INSTALL_PENDING_SUFFIX
        ))
    }

    fn siblings(&self, token: &str) -> TransactionPaths {
        TransactionPaths {
            intent: self.intent_path(),
            new: self.parent.join(format!(".{}.new.{token}", self.name)),
            backup: self.parent.join(format!(".{}.bak.{token}", self.name)),
        }
    }

    fn begin(&self) -> Result<TransactionPaths, SkillMgrError> {
        let (token, paths) = loop {
            let token = opaque_hex_token_32()?;
            let paths = self.siblings(&token);
            if symlink_metadata_optional(&paths.new)?.is_none()
                && symlink_metadata_optional(&paths.backup)?.is_none()
            {
                break (token, paths);
            }
        };
        let intent = InstallIntent {
            schema_version: INTENT_SCHEMA_VERSION,
            name: self.name.clone(),
            token,
        };
        let bytes = serde_json::to_vec(&intent)
            .map_err(|err| io_at(&paths.intent, io::Error::other(err)))?;
        atomic_write_bytes(&paths.intent, &bytes, self.private)
            .map_err(|err| io_at(&paths.intent, err))?;
        Ok(paths)
    }

    pub(super) fn recover(&self) -> Result<(), SkillMgrError> {
        let path = self.intent_path();
        let conflict = || SkillMgrError::RecoveryRequired(path.clone());
        let Some(meta) = symlink_metadata_optional(&path).map_err(|_| conflict())? else {
            return Ok(());
        };
        if !meta.is_file() || is_link(&meta) {
            return Err(conflict());
        }
        let body = read_regular_file(&path, 4096).map_err(|_| conflict())?;
        if body.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
            return Err(conflict());
        }
        let intent: InstallIntent = serde_json::from_slice(&body).map_err(|_| conflict())?;
        if intent.schema_version != INTENT_SCHEMA_VERSION
            || require_skill_name(&intent.name).is_err()
            || intent.name != self.name
            || !valid_token(&intent.token)
        {
            return Err(conflict());
        }

        let paths = self.siblings(&intent.token);
        let workspace = symlink_metadata_optional(&self.target).map_err(|_| conflict())?;
        let backup = symlink_metadata_optional(&paths.backup).map_err(|_| conflict())?;
        let unpublished = symlink_metadata_optional(&paths.new).map_err(|_| conflict())?;
        if unpublished
            .as_ref()
            .is_some_and(|meta| !meta.is_dir() || is_link(meta))
            || (backup.is_some() && workspace.is_some() && unpublished.is_some())
            || workspace.as_ref().is_some_and(|meta| {
                if backup.is_some() {
                    !meta.is_dir() || is_link(meta)
                } else {
                    !install_target_type(meta)
                }
            })
            || backup
                .as_ref()
                .is_some_and(|meta| !install_target_type(meta))
        {
            return Err(conflict());
        }
        if backup.is_some() {
            if workspace.is_some() {
                remove_entry_force(&paths.backup).map_err(|_| conflict())?;
            } else {
                rename_with_retry(&paths.backup, &self.target).map_err(|_| conflict())?;
            }
        }
        remove_entry_force(&paths.new).map_err(|_| conflict())?;
        fs::remove_file(&path).map_err(|_| conflict())
    }
}

fn valid_token(token: &str) -> bool {
    token.len() == 32
        && token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn install_target_type(meta: &Metadata) -> bool {
    meta.is_file() || meta.is_dir() || is_link(meta)
}

fn symlink_metadata_optional(path: &Path) -> Result<Option<Metadata>, SkillMgrError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_at(path, err)),
    }
}

fn prepare_install(
    paths: &TransactionPaths,
    record: &StagedRecord,
    opts: &CommitOptions,
    private: bool,
    before: &mut impl FnMut(PublishStep) -> io::Result<()>,
) -> Result<(), SkillMgrError> {
    before(PublishStep::Copy).map_err(|err| io_at(&paths.new, err))?;
    copy_tree(&record.package, &paths.new, private)?;
    if package_digest(&paths.new)?.1 != record.preview.content_digest {
        return Err(SkillMgrError::StageDigestMismatch {
            stage_id: record.preview.stage_id.clone(),
        });
    }
    if private {
        let path = paths.new.join(INSTALL_SIDECAR_NAME);
        let now = opts.now.unwrap_or_else(unix_now_secs);
        let sidecar = InstallRecord {
            schema_version: INSTALL_SCHEMA_VERSION,
            name: record.preview.name.clone(),
            source_type: record.preview.source_type.label().into(),
            source: record.normalized_source.clone(),
            subpath: record.preview.subpath.clone(),
            resolved_commit: record.preview.resolved_commit.clone(),
            sha256: record.preview.sha256.clone(),
            installed_at: opts.preserve_installed_at.unwrap_or(now),
            updated_at: now,
        };
        let bytes =
            serde_json::to_vec(&sidecar).map_err(|err| io_at(&path, io::Error::other(err)))?;
        before(PublishStep::WriteRecord).map_err(|err| io_at(&path, err))?;
        atomic_write_bytes(&path, &bytes, true).map_err(|err| io_at(&path, err))?;
    }
    Ok(())
}

fn publish_install(
    paths: &TransactionPaths,
    target: &Path,
    had_target: bool,
    before: &mut impl FnMut(PublishStep) -> io::Result<()>,
) -> Result<(), SkillMgrError> {
    if had_target {
        rename_with_retry(target, &paths.backup).map_err(|err| io_at(target, err))?;
    }
    let publish =
        before(PublishStep::Publish).and_then(|()| rename_into_vacancy(&paths.new, target));
    let Err(publish) = publish else {
        return Ok(());
    };
    if had_target
        && let Err(rollback) =
            before(PublishStep::Rollback).and_then(|()| rename_into_vacancy(&paths.backup, target))
    {
        return Err(SkillMgrError::PublishRollback {
            publish,
            rollback,
            backup: paths.backup.clone(),
        });
    }
    Err(io_at(target, publish))
}

fn rename_into_vacancy(source: &Path, target: &Path) -> io::Result<()> {
    match fs::symlink_metadata(target) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "skill target changed during publication",
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => rename_with_retry(source, target),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skillmgr::SourceType;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "arbitrate-stage-test-{}",
                opaque_hex_token_32().unwrap()
            ));
            fs::create_dir(&path).unwrap();
            Self(canonical_project_root(&path).unwrap())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = remove_entry_force(&self.0);
        }
    }

    fn package(path: &Path, description: &str) {
        fs::create_dir_all(path).unwrap();
        fs::write(
            path.join("SKILL.md"),
            format!("---\nname: alpha\ndescription: {description}\n---\nbody\n"),
        )
        .unwrap();
    }

    fn stage_local_package(store: &StageStore, source: &Path) -> StagePreview {
        store
            .stage(&StageOptions {
                source: source.to_string_lossy().into_owned(),
                source_type: SourceType::Local,
                name: None,
                subpath: None,
                sha256: None,
                tarball_fetcher: None,
                git_fetcher: None,
            })
            .unwrap()
    }

    fn package_dir(store: &StageStore, id: &str) -> PathBuf {
        store
            .entries
            .lock()
            .unwrap()
            .get(id)
            .unwrap()
            .record
            .package
            .clone()
    }

    #[test]
    fn commit_publish_failure_preserves_stage_and_target() {
        for failure in [
            PublishStep::Copy,
            PublishStep::WriteRecord,
            PublishStep::Publish,
        ] {
            let fixture = Fixture::new();
            let source = fixture.0.join("source");
            package(&source, "new");
            let parent = fixture.0.join("skills");
            let target = parent.join("alpha");
            package(&target, "old");
            fs::write(target.join(".install.json"), b"original sidecar").unwrap();
            let old = fs::read(target.join("SKILL.md")).unwrap();

            let store = StageStore::new();
            let preview = stage_local_package(&store, &source);
            let options = CommitOptions {
                user_dir: Some(parent.clone()),
                force: true,
                now: Some(100),
                ..CommitOptions::default()
            };
            let lock = TargetLock::open(&parent, "alpha", true, true).unwrap();
            let result = store.commit_using(&preview.stage_id, &options, &lock, |step| {
                assert!(matches!(
                    store.discard(&preview.stage_id),
                    Err(SkillMgrError::StageBusy(_))
                ));
                if step == failure {
                    if step == PublishStep::Copy {
                        let intent: InstallIntent =
                            serde_json::from_slice(&fs::read(lock.intent_path()).unwrap()).unwrap();
                        let unpublished = lock.siblings(&intent.token).new;
                        fs::create_dir(&unpublished).unwrap();
                        fs::write(unpublished.join("partially-copied"), b"partial").unwrap();
                    }
                    Err(io::Error::other("injected publish failure"))
                } else {
                    Ok(())
                }
            });
            assert!(matches!(result, Err(SkillMgrError::Io { .. })));
            let existing = fs::read(target.join("SKILL.md")).ok();
            let snapshot = store.peek(&preview.stage_id).ok();
            assert_eq!(
                (existing, snapshot),
                (Some(old), Some(preview.clone())),
                "old target and original stage must survive a failed publication"
            );
            assert_eq!(
                fs::read(target.join(".install.json")).unwrap(),
                b"original sidecar"
            );
            assert!(!lock.intent_path().exists());
            assert_eq!(fs::read_dir(&parent).unwrap().count(), 2);
            drop(lock);
            let installed = store.commit(&preview.stage_id, &options).unwrap();
            assert_eq!(installed.dir, target);
            assert!(matches!(
                store.peek(&preview.stage_id),
                Err(SkillMgrError::UnknownStageId(_))
            ));
        }
    }

    #[test]
    fn failed_rollback_retains_backup_then_recovery_preserves_the_old_install() {
        let fixture = Fixture::new();
        let source = fixture.0.join("source");
        package(&source, "new");
        let parent = fixture.0.join("skills");
        let target = parent.join("alpha");
        package(&target, "old");
        let old = fs::read(target.join("SKILL.md")).unwrap();
        fs::write(target.join(INSTALL_SIDECAR_NAME), b"original sidecar").unwrap();
        let opts = CommitOptions {
            user_dir: Some(parent.clone()),
            force: true,
            ..CommitOptions::default()
        };

        let store = StageStore::new();
        let preview = stage_local_package(&store, &source);
        let lock = TargetLock::open(&parent, "alpha", true, true).unwrap();
        let error = store
            .commit_using(&preview.stage_id, &opts, &lock, |step| {
                if matches!(step, PublishStep::Publish | PublishStep::Rollback) {
                    Err(io::Error::other("interrupted publication and rollback"))
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
        let SkillMgrError::PublishRollback { backup, .. } = error else {
            panic!("{error}");
        };
        let intent: InstallIntent =
            serde_json::from_slice(&fs::read(lock.intent_path()).unwrap()).unwrap();
        assert_eq!((intent.schema_version, intent.name.as_str()), (1, "alpha"));
        assert!(valid_token(&intent.token));
        assert!(!target.exists());
        assert_eq!(fs::read(backup.join("SKILL.md")).unwrap(), old);
        assert_eq!(store.peek(&preview.stage_id).unwrap(), preview);
        drop(lock);

        let reopened = TargetLock::open(&parent, "alpha", true, false).unwrap();
        for _ in 0..2 {
            reopened.recover().unwrap();
            assert_eq!(fs::read(target.join("SKILL.md")).unwrap(), old);
            assert_eq!(
                fs::read(target.join(INSTALL_SIDECAR_NAME)).unwrap(),
                b"original sidecar"
            );
            assert!(!backup.exists());
            assert!(!reopened.intent_path().exists());
        }
        drop(reopened);
        assert_eq!(store.commit(&preview.stage_id, &opts).unwrap().dir, target);
        assert_eq!(
            fs::read(target.join("SKILL.md")).unwrap(),
            fs::read(source.join("SKILL.md")).unwrap()
        );
    }

    #[test]
    fn published_stage_is_consumed_even_if_cleanup_needs_recovery() {
        let fixture = Fixture::new();
        let source = fixture.0.join("source");
        package(&source, "new");
        let parent = fixture.0.join("skills");
        let target = parent.join("alpha");
        package(&target, "old");
        let opts = CommitOptions {
            user_dir: Some(parent.clone()),
            force: true,
            ..CommitOptions::default()
        };
        let store = StageStore::new();
        let preview = stage_local_package(&store, &source);
        let directory = package_dir(&store, &preview.stage_id);
        let lock = TargetLock::open(&parent, "alpha", true, true).unwrap();
        let result = store
            .commit_using(&preview.stage_id, &opts, &lock, |step| {
                if step == PublishStep::CleanBackup {
                    Err(io::Error::other("interrupted cleanup"))
                } else {
                    Ok(())
                }
            })
            .unwrap();
        assert_eq!(result.warnings.len(), 1);
        assert!(lock.intent_path().is_file());
        assert!(!directory.exists());
        assert!(matches!(
            store.peek(&preview.stage_id),
            Err(SkillMgrError::UnknownStageId(_))
        ));

        let installed = fs::read(target.join("SKILL.md")).unwrap();
        lock.recover().unwrap();
        assert!(!lock.intent_path().exists());
        assert_eq!(fs::read(target.join("SKILL.md")).unwrap(), installed);
        assert_eq!(fs::read_dir(parent).unwrap().count(), 2);
    }

    #[test]
    fn staged_preview_is_bounded_and_digest_mismatch_only_consumes_tampered_stage() {
        let fixture = Fixture::new();
        let source = fixture.0.join("source");
        package(&source, "new");
        let body = "技".repeat(BODY_PREVIEW_CHARS + 25);
        let input = format!("---\nname: alpha\ndescription: test\n---\n\n{body}\n");
        fs::write(source.join("SKILL.md"), &input).unwrap();
        let store = StageStore::new();
        let preview = stage_local_package(&store, &source);
        let id = &preview.stage_id;
        let directory = package_dir(&store, id);
        assert_eq!(preview.body_preview, "技".repeat(BODY_PREVIEW_CHARS));
        assert_eq!(preview.files, ["SKILL.md"]);
        assert_eq!(
            store.read_staged_file(id, "SKILL.md").unwrap(),
            input.as_bytes()
        );
        assert!(matches!(
            store.read_staged_file(id, "../SKILL.md"),
            Err(SkillMgrError::UnsafeArchivePath(_))
        ));
        #[cfg(unix)]
        {
            let nested = directory.join("alias");
            std::os::unix::fs::symlink(&source, &nested).unwrap();
            assert!(matches!(
                store.read_staged_file(id, "alias/SKILL.md"),
                Err(SkillMgrError::UnsafeArchivePath(_))
            ));
            fs::remove_file(nested).unwrap();
        }

        let mut opts = CommitOptions {
            user_dir: Some(fixture.0.join("skills")),
            expected_content_digest: Some("wrong-input".into()),
            ..CommitOptions::default()
        };
        assert!(matches!(
            store.commit(id, &opts),
            Err(SkillMgrError::InvalidInput(_))
        ));
        assert_eq!(store.peek(id).unwrap(), preview);
        fs::write(directory.join("SKILL.md"), b"replaced").unwrap();
        opts.expected_content_digest = Some(preview.content_digest.clone());
        assert!(
            matches!(store.commit(id, &opts), Err(SkillMgrError::StageDigestMismatch { stage_id }) if stage_id == *id)
        );
        assert!(matches!(
            store.peek(id),
            Err(SkillMgrError::UnknownStageId(_))
        ));
        assert!(!directory.exists());
    }

    #[test]
    fn dropping_store_releases_uncommitted_stage() {
        let fixture = Fixture::new();
        let source = fixture.0.join("source");
        package(&source, "new");
        let store = StageStore::new();
        let preview = stage_local_package(&store, &source);
        let directory = package_dir(&store, &preview.stage_id);
        assert!(directory.is_dir());
        drop(store);
        assert!(!directory.exists());
    }

    #[test]
    fn prepare_install_digest_mismatch_consumes_and_cleans_stage() {
        let fixture = Fixture::new();
        let source = fixture.0.join("source");
        package(&source, "new");
        let parent = fixture.0.join("skills");
        let store = StageStore::new();
        let preview = stage_local_package(&store, &source);
        let id = &preview.stage_id;
        let directory = package_dir(&store, id);
        let stage_root = directory.parent().unwrap().to_path_buf();
        let lock = TargetLock::open(&parent, "alpha", true, true).unwrap();
        let opts = CommitOptions {
            user_dir: Some(parent.clone()),
            ..CommitOptions::default()
        };

        let result = store.commit_using(id, &opts, &lock, |step| {
            if step == PublishStep::Copy {
                fs::write(directory.join("SKILL.md"), b"tampered mid-commit").unwrap();
            }
            Ok(())
        });

        assert!(
            matches!(result, Err(SkillMgrError::StageDigestMismatch { stage_id }) if stage_id == *id)
        );
        assert!(matches!(
            store.peek(id),
            Err(SkillMgrError::UnknownStageId(_))
        ));
        assert!(!stage_root.exists());
        assert!(!lock.target.exists());
        assert!(!lock.intent_path().exists());
    }
}
