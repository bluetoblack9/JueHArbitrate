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
use super::binding::{NodeId, PreparedInstallTarget, node_id_optional};
#[cfg(unix)]
use super::held_dir::{HeldDir, NodeKind};
use super::manage::resolve_parent;
use super::{
    BODY_PREVIEW_CHARS, CommitOptions, GitFetchRequest, InstallResult, MAX_ARCHIVE_EXTRACTED_BYTES,
    MAX_PACKAGE_FILES, STAGING_DIR_PREFIX, SkillMgrError, SourceType, StageOptions, StagePreview,
    detect_source_type, io_at, is_link, require_skill_name, split_ref_fragment,
};

const INTENT_SCHEMA_VERSION: u32 = 1;

#[cfg(unix)]
mod unix_copy;

type BoundCommit<'a> = (
    &'a PreparedInstallTarget,
    &'a mut dyn FnMut() -> Result<(), SkillMgrError>,
);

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
        self.stage_checked(opts, || Ok(()))
    }

    /// Checks the caller's permission before downloads and staging writes, and
    /// drops the private staging directory if permission ends during fetching.
    pub fn stage_checked(
        &self,
        opts: &StageOptions,
        mut gate: impl FnMut() -> Result<(), SkillMgrError>,
    ) -> Result<StagePreview, SkillMgrError> {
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
        gate()?;
        let archive = if source_type == SourceType::Https {
            Some(download_archive(source, opts)?)
        } else {
            None
        };

        gate()?;
        let directory = StageDir::new()?;
        let package = directory.0.join("pkg");
        let (normalized_source, resolved_commit) = match source_type {
            SourceType::Local => (stage_local(source, &package)?, None),
            SourceType::Git => {
                let commit = stage_git(source, opts, &directory.0, &package, &mut gate)?;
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
        gate()?;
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

    /// Commits to the same physical destination shown before approval.
    /// The caller's gate is checked before directory creation, after acquiring the
    /// installation lock, and just before the transaction publishes.
    pub fn commit_prepared(
        &self,
        stage_id: &str,
        opts: &CommitOptions,
        target: PreparedInstallTarget,
        gate: impl FnMut() -> Result<(), SkillMgrError>,
    ) -> Result<InstallResult, SkillMgrError> {
        self.commit_prepared_using(stage_id, opts, target, gate, |_| Ok(()))
    }

    fn commit_prepared_using(
        &self,
        stage_id: &str,
        opts: &CommitOptions,
        mut target: PreparedInstallTarget,
        mut gate: impl FnMut() -> Result<(), SkillMgrError>,
        before: impl FnMut(PublishStep) -> io::Result<()>,
    ) -> Result<InstallResult, SkillMgrError> {
        gate()?;
        target.verify()?;
        let reservation = self.reserve(stage_id)?;
        let name = &reservation.record.preview.name;
        if opts.project != target.project()
            || target
                .path()
                .file_name()
                .is_none_or(|part| part != name.as_str())
        {
            return Err(target.changed());
        }
        validate_expected(&reservation.record, opts)?;
        self.validate_digest(&reservation, opts)?;
        target.materialize(&mut gate)?;
        gate()?;
        target.verify()?;
        let lock = TargetLock::lock_prepared(&target, name, !opts.project)?;
        gate()?;
        target.verify()?;
        self.commit_reserved(reservation, opts, &lock, Some((&target, &mut gate)), before)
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
        before: impl FnMut(PublishStep) -> io::Result<()>,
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
        self.validate_digest(&reservation, opts)?;
        self.commit_reserved(reservation, opts, target, None, before)
    }

    fn validate_digest(
        &self,
        reservation: &Reservation<'_>,
        opts: &CommitOptions,
    ) -> Result<(), SkillMgrError> {
        let record = &reservation.record;
        if reject_reserved_metadata(&record.package).is_err()
            || !package_digest(&record.package)
                .is_ok_and(|(_, digest)| digest == record.preview.content_digest)
        {
            reservation.consume();
            return Err(SkillMgrError::StageDigestMismatch {
                stage_id: reservation.id.to_owned(),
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
        Ok(())
    }

    fn commit_reserved(
        &self,
        reservation: Reservation<'_>,
        opts: &CommitOptions,
        target: &TargetLock,
        mut binding: Option<BoundCommit<'_>>,
        mut before: impl FnMut(PublishStep) -> io::Result<()>,
    ) -> Result<InstallResult, SkillMgrError> {
        let record = &reservation.record;
        target.recover()?;
        if let Some((binding, gate)) = &mut binding {
            gate()?;
            binding.verify_parents()?;
        }
        let old = target.install_entry(&target.target)?;
        if old == Some(InstallEntry::Other) {
            return Err(SkillMgrError::InvalidInput(format!(
                "invalid skill target {}",
                target.target.display()
            )));
        }
        if old.is_some() && !opts.force {
            return Err(SkillMgrError::AlreadyExists(target.target.clone()));
        }
        let bound_target = binding.as_ref().map(|(binding, _)| *binding);
        // Recovery is allowed to restore the old package. Bind that post-recovery target
        // before the copy so later publication still applies to the same entry.
        let observed = if bound_target.is_some() {
            target.target_identity()?
        } else {
            None
        };
        let transaction = target.begin()?;
        let mut prepared = None;
        let outcome = (|| {
            prepare_install(
                target,
                &transaction,
                record,
                opts,
                &mut prepared,
                |step, path| {
                    before(step).map_err(|err| io_at(path, err))?;
                    target.verify_lock()?;
                    if let Some((binding, gate)) = &mut binding {
                        gate()?;
                        binding.verify_parents()?;
                    }
                    Ok(())
                },
            )?;
            if let Some((binding, gate)) = &mut binding {
                before(PublishStep::Publish).map_err(|err| io_at(binding.path(), err))?;
                gate()?;
                binding.verify_parents()?;
                if target.target_identity()? != observed {
                    return Err(binding.changed());
                }
                publish_install(
                    target,
                    &transaction,
                    &target.target,
                    old.is_some(),
                    prepared.as_ref(),
                    &mut |step| {
                        if step == PublishStep::Publish {
                            Ok(())
                        } else {
                            before(step)
                        }
                    },
                )
            } else {
                publish_install(
                    target,
                    &transaction,
                    &target.target,
                    old.is_some(),
                    prepared.as_ref(),
                    &mut before,
                )
            }
        })();
        if let Err(err) = outcome {
            if matches!(err, SkillMgrError::StageDigestMismatch { .. }) {
                reservation.consume();
            }
            if !matches!(err, SkillMgrError::PublishRollback { .. }) {
                // A leftover intent lets the next operation retry cleanup if either removal fails.
                if target.verify_lock().is_ok()
                    && target
                        .verify_copy(&transaction.new, prepared.as_ref())
                        .is_ok()
                    && target.remove_entry(&transaction.new).is_ok()
                {
                    let _ = target.remove_intent(&transaction.intent);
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
        let cleanup = (|| {
            before(PublishStep::CleanBackup).map_err(|err| io_at(&target.parent, err))?;
            target.verify_lock()?;
            target
                .remove_entry(&transaction.backup)
                .map_err(|err| io_at(&transaction.backup, err))?;
            target
                .remove_intent(&transaction.intent)
                .map_err(|err| io_at(&transaction.intent, err))
        })();
        if let Err(err) = cleanup {
            warnings.push(format!(
                "could not clean up published skill {}: {err}",
                target.target.display()
            ));
        }
        Ok(InstallResult {
            name: record.preview.name.clone(),
            dir: bound_target
                .map_or(target.target.as_path(), PreparedInstallTarget::path)
                .to_owned(),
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
    mut gate: impl FnMut() -> Result<(), SkillMgrError>,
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
    gate()?;
    let result = fetcher.fetch_repo(&request)?;
    gate()?;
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
    read_bounded(file, path, max_bytes)
}

fn read_bounded(file: File, path: &Path, max_bytes: u64) -> Result<Vec<u8>, SkillMgrError> {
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
    #[cfg(unix)]
    held_parent: Option<File>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InstallEntry {
    File,
    Directory,
    Link,
    Other,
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
    fn lock_prepared(
        target: &PreparedInstallTarget,
        name: &str,
        private: bool,
    ) -> Result<Self, SkillMgrError> {
        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            let parent = target.path().parent().expect("prepared parent");
            let handle = target
                .parent_file()
                .try_clone()
                .map_err(|error| io_at(parent, error))?;
            let lock_name = format!(".{name}.install.lock");
            let file = HeldDir::new(&handle)
                .open_lock(OsStr::new(&lock_name), if private { 0o600 } else { 0o644 })
                .map_err(|error| io_at(&parent.join(&lock_name), error))?;
            let mut lock = Self::with_lock_file(parent, name, private, file)?;
            lock.held_parent = Some(handle);
            Ok(lock)
        }
        #[cfg(not(unix))]
        Self::lock_in(
            target.path().parent().expect("prepared parent"),
            name,
            private,
        )
    }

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

        Self::lock_in(&parent, name, private)
    }

    fn lock_in(parent: &Path, name: &str, private: bool) -> Result<Self, SkillMgrError> {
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
        Self::with_lock_file(parent, name, private, file)
    }

    fn with_lock_file(
        parent: &Path,
        name: &str,
        private: bool,
        file: File,
    ) -> Result<Self, SkillMgrError> {
        let lock_path = parent.join(format!(".{name}.install.lock"));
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
            parent: parent.to_owned(),
            name: name.to_owned(),
            private,
            _file: file,
            #[cfg(unix)]
            held_parent: None,
        })
    }

    #[cfg(unix)]
    fn held(&self) -> Option<HeldDir<'_>> {
        self.held_parent.as_ref().map(HeldDir::new)
    }

    fn install_entry(&self, path: &Path) -> Result<Option<InstallEntry>, SkillMgrError> {
        #[cfg(unix)]
        if let Some(dir) = self.held() {
            return match dir.stat(path.file_name().expect("install entry")) {
                Ok(node) => Ok(Some(match node.kind {
                    NodeKind::File => InstallEntry::File,
                    NodeKind::Directory => InstallEntry::Directory,
                    NodeKind::Symlink => InstallEntry::Link,
                    NodeKind::Other => InstallEntry::Other,
                })),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(io_at(path, error)),
            };
        }
        Ok(symlink_metadata_optional(path)?.map(|meta| {
            if is_link(&meta) {
                InstallEntry::Link
            } else if meta.is_file() {
                InstallEntry::File
            } else if meta.is_dir() {
                InstallEntry::Directory
            } else {
                InstallEntry::Other
            }
        }))
    }

    fn target_identity(&self) -> Result<Option<NodeId>, SkillMgrError> {
        #[cfg(unix)]
        if let Some(dir) = self.held() {
            return match dir.stat(std::ffi::OsStr::new(&self.name)) {
                Ok(node) => Ok(Some(NodeId(node.dev, node.ino))),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(io_at(&self.target, error)),
            };
        }
        node_id_optional(&self.target)
    }

    fn verify_lock(&self) -> Result<(), SkillMgrError> {
        #[cfg(unix)]
        if let Some(dir) = self.held() {
            use std::os::unix::fs::MetadataExt;
            let name = format!(".{}.install.lock", self.name);
            let path = self.parent.join(&name);
            let meta = self._file.metadata().map_err(|error| io_at(&path, error))?;
            let entry = dir
                .stat(std::ffi::OsStr::new(&name))
                .map_err(|error| io_at(&path, error))?;
            if entry.kind != NodeKind::File || (entry.dev, entry.ino) != (meta.dev(), meta.ino()) {
                return Err(SkillMgrError::TargetChanged(path));
            }
        }
        Ok(())
    }

    fn remove_entry(&self, path: &Path) -> io::Result<()> {
        #[cfg(unix)]
        if let Some(dir) = self.held() {
            return dir.remove(path.file_name().expect("install entry"));
        }
        remove_entry_force(path)
    }

    fn remove_intent(&self, path: &Path) -> io::Result<()> {
        #[cfg(unix)]
        if let Some(dir) = self.held() {
            return dir.remove_file(path.file_name().expect("intent filename"));
        }
        fs::remove_file(path)
    }

    fn move_entry(&self, source: &Path, destination: &Path, exclusive: bool) -> io::Result<()> {
        #[cfg(unix)]
        if let Some(dir) = self.held() {
            return dir.rename_exclusive(
                source.file_name().expect("install source"),
                destination.file_name().expect("install destination"),
            );
        }
        if exclusive {
            rename_into_vacancy(source, destination)
        } else {
            rename_with_retry(source, destination)
        }
    }

    fn copy_package(
        &self,
        source: &Path,
        path: &Path,
        opened: &mut Option<File>,
    ) -> Result<String, SkillMgrError> {
        #[cfg(unix)]
        if let Some(dir) = self.held() {
            return unix_copy::copy_verified(source, dir, path, self.private, opened);
        }
        #[cfg(not(unix))]
        let _ = opened;
        copy_tree(source, path, self.private)?;
        Ok(package_digest(path)?.1)
    }

    fn verify_copy(&self, path: &Path, opened: Option<&File>) -> io::Result<()> {
        #[cfg(unix)]
        if let Some(dir) = self.held() {
            use std::os::unix::fs::MetadataExt;
            let actual = dir.stat(path.file_name().expect("prepared package filename"));
            match (opened, actual) {
                (None, Err(error)) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                (Some(file), Ok(node)) => {
                    let meta = file.metadata()?;
                    if node.kind == NodeKind::Directory
                        && (node.dev, node.ino) == (meta.dev(), meta.ino())
                    {
                        return Ok(());
                    }
                }
                _ => {}
            }
            return Err(io::Error::other("prepared skill directory changed"));
        }
        #[cfg(not(unix))]
        let _ = (path, opened);
        Ok(())
    }

    fn write_sidecar(&self, path: &Path, bytes: &[u8], opened: Option<&File>) -> io::Result<()> {
        #[cfg(unix)]
        if let Some(dir) = opened {
            self.verify_copy(path.parent().expect("sidecar parent"), opened)?;
            return HeldDir::new(dir)
                .write_atomic(path.file_name().expect("sidecar filename"), bytes);
        }
        #[cfg(not(unix))]
        let _ = (self, opened);
        atomic_write_bytes(path, bytes, true)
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
        self.verify_lock()?;
        let (token, paths) = loop {
            let token = opaque_hex_token_32()?;
            let paths = self.siblings(&token);
            if self.install_entry(&paths.new)?.is_none()
                && self.install_entry(&paths.backup)?.is_none()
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
        self.write_intent(&paths.intent, &bytes)?;
        Ok(paths)
    }

    fn write_intent(&self, path: &Path, bytes: &[u8]) -> Result<(), SkillMgrError> {
        #[cfg(unix)]
        if let Some(dir) = self.held() {
            let mode = if self.private { 0o600 } else { 0o644 };
            return dir
                .write_atomic_exclusive(path.file_name().expect("intent filename"), bytes, mode)
                .map_err(|error| io_at(path, error));
        }
        atomic_write_bytes(path, bytes, self.private).map_err(|error| io_at(path, error))
    }

    fn read_intent(&self, path: &Path) -> Result<Vec<u8>, SkillMgrError> {
        #[cfg(unix)]
        if let Some(dir) = self.held() {
            let file = dir
                .open(path.file_name().expect("intent filename"))
                .map_err(|error| io_at(path, error))?;
            return read_bounded(file, path, 4096);
        }
        read_regular_file(path, 4096)
    }

    pub(super) fn recover(&self) -> Result<(), SkillMgrError> {
        self.verify_lock()?;
        let path = self.intent_path();
        let conflict = || SkillMgrError::RecoveryRequired(path.clone());
        let Some(meta) = self.install_entry(&path).map_err(|_| conflict())? else {
            return Ok(());
        };
        if meta != InstallEntry::File {
            return Err(conflict());
        }
        let body = self.read_intent(&path).map_err(|_| conflict())?;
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
        let workspace = self.install_entry(&self.target).map_err(|_| conflict())?;
        let backup = self.install_entry(&paths.backup).map_err(|_| conflict())?;
        let unpublished = self.install_entry(&paths.new).map_err(|_| conflict())?;
        if unpublished.is_some_and(|entry| entry != InstallEntry::Directory)
            || (backup.is_some() && workspace.is_some() && unpublished.is_some())
            || workspace.is_some_and(|entry| {
                if backup.is_some() {
                    entry != InstallEntry::Directory
                } else {
                    entry == InstallEntry::Other
                }
            })
            || backup == Some(InstallEntry::Other)
        {
            return Err(conflict());
        }
        if backup.is_some() {
            if workspace.is_some() {
                self.remove_entry(&paths.backup).map_err(|_| conflict())?;
            } else {
                self.move_entry(&paths.backup, &self.target, false)
                    .map_err(|_| conflict())?;
            }
        }
        self.remove_entry(&paths.new).map_err(|_| conflict())?;
        self.remove_intent(&path).map_err(|_| conflict())
    }
}

fn valid_token(token: &str) -> bool {
    token.len() == 32
        && token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn symlink_metadata_optional(path: &Path) -> Result<Option<Metadata>, SkillMgrError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_at(path, err)),
    }
}

fn prepare_install(
    lock: &TargetLock,
    paths: &TransactionPaths,
    record: &StagedRecord,
    opts: &CommitOptions,
    opened: &mut Option<File>,
    mut before: impl FnMut(PublishStep, &Path) -> Result<(), SkillMgrError>,
) -> Result<(), SkillMgrError> {
    before(PublishStep::Copy, &paths.new)?;
    if lock.copy_package(&record.package, &paths.new, opened)? != record.preview.content_digest {
        return Err(SkillMgrError::StageDigestMismatch {
            stage_id: record.preview.stage_id.clone(),
        });
    }
    if lock.private {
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
        before(PublishStep::WriteRecord, &path)?;
        lock.write_sidecar(&path, &bytes, opened.as_ref())
            .map_err(|err| io_at(&path, err))?;
    }
    Ok(())
}

fn publish_install(
    lock: &TargetLock,
    paths: &TransactionPaths,
    target: &Path,
    had_target: bool,
    prepared: Option<&File>,
    before: &mut impl FnMut(PublishStep) -> io::Result<()>,
) -> Result<(), SkillMgrError> {
    lock.verify_lock()?;
    lock.verify_copy(&paths.new, prepared)
        .map_err(|err| io_at(&paths.new, err))?;
    if had_target {
        lock.move_entry(target, &paths.backup, false)
            .map_err(|err| io_at(target, err))?;
    }
    let publish = before(PublishStep::Publish)
        .and_then(|()| lock.verify_lock().map_err(io::Error::other))
        .and_then(|()| lock.verify_copy(&paths.new, prepared))
        .and_then(|()| lock.move_entry(&paths.new, target, true));
    let Err(publish) = publish else {
        return Ok(());
    };
    if had_target
        && let Err(rollback) = before(PublishStep::Rollback)
            .and_then(|()| lock.verify_lock().map_err(io::Error::other))
            .and_then(|()| lock.move_entry(&paths.backup, target, true))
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

    #[cfg(unix)]
    mod held_parent_tests;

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
    fn revoked_while_waiting_for_install_lock_does_not_recover_or_prepare() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;

        let fixture = Fixture::new();
        let source = fixture.0.join("source");
        package(&source, "new");
        let parent = fixture.0.join("skills");
        fs::create_dir(&parent).unwrap();
        let lock = TargetLock::open(&parent, "alpha", true, true).unwrap();
        let intent = lock.intent_path();
        // An authorization failure must leave even a recoverable, valid intent alone.
        let transaction = lock.begin().unwrap();
        fs::create_dir(&transaction.new).unwrap();
        let intent_bytes = fs::read(&intent).unwrap();

        let store = StageStore::new();
        let stage = stage_local_package(&store, &source);
        let prepared = super::super::prepare_install_target("alpha", false, &parent).unwrap();
        let live = AtomicBool::new(true);
        let (ready, waiting) = mpsc::channel();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let mut checks = 0;
                store.commit_prepared(&stage.stage_id, &CommitOptions::default(), prepared, || {
                    checks += 1;
                    if checks == 2 {
                        ready.send(()).unwrap();
                        return Ok(());
                    }
                    if live.load(Ordering::SeqCst) {
                        Ok(())
                    } else {
                        Err(SkillMgrError::EffectInterrupted)
                    }
                })
            });
            waiting
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            live.store(false, Ordering::SeqCst);
            drop(lock);
            assert!(matches!(
                worker.join().unwrap(),
                Err(SkillMgrError::EffectInterrupted)
            ));
        });
        assert_eq!(fs::read(intent).unwrap(), intent_bytes);
        assert!(transaction.new.is_dir());
        assert!(!parent.join("alpha").exists());
        assert!(store.peek(&stage.stage_id).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn parent_replaced_before_publication_preserves_old_install_and_stage() {
        for step in [
            PublishStep::Copy,
            PublishStep::WriteRecord,
            PublishStep::Publish,
        ] {
            assert_parent_replacement_preserves_install(step);
        }
    }

    #[cfg(unix)]
    fn assert_parent_replacement_preserves_install(replace_at: PublishStep) {
        let fixture = Fixture::new();
        let source = fixture.0.join("source");
        package(&source, "new");
        let parent = fixture.0.join("skills");
        let moved = fixture.0.join("skills-moved");
        package(&parent.join("alpha"), "old");
        let old = fs::read(parent.join("alpha/SKILL.md")).unwrap();
        let store = StageStore::new();
        let stage = stage_local_package(&store, &source);
        let prepared = super::super::prepare_install_target("alpha", false, &parent).unwrap();
        let opts = CommitOptions {
            force: true,
            ..CommitOptions::default()
        };
        let result = store.commit_prepared_using(
            &stage.stage_id,
            &opts,
            prepared,
            || Ok(()),
            |step| {
                if step == replace_at {
                    fs::rename(&parent, &moved)?;
                    fs::create_dir(&parent)?;
                }
                Ok(())
            },
        );
        assert!(matches!(result, Err(SkillMgrError::TargetChanged(_))));
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
        assert_eq!(fs::read(moved.join("alpha/SKILL.md")).unwrap(), old);
        assert!(!moved.join(".alpha.install-pending.json").exists());
        assert_eq!(fs::read_dir(&moved).unwrap().count(), 2);
        assert!(store.peek(&stage.stage_id).is_ok());
    }

    #[test]
    fn cancellation_after_publish_reports_commit_and_cleanup_failure() {
        use std::cell::Cell;

        let fixture = Fixture::new();
        let source = fixture.0.join("source");
        package(&source, "new");
        let parent = fixture.0.join("skills");
        let store = StageStore::new();
        let stage = stage_local_package(&store, &source);
        let target = super::super::prepare_install_target("alpha", false, &parent).unwrap();
        let cancelled = Cell::new(false);
        let outcome = store
            .commit_prepared_using(
                &stage.stage_id,
                &CommitOptions::default(),
                target,
                || {
                    if cancelled.get() {
                        Err(SkillMgrError::EffectInterrupted)
                    } else {
                        Ok(())
                    }
                },
                |step| {
                    if step == PublishStep::CleanBackup {
                        cancelled.set(true);
                        return Err(io::Error::other("injected cleanup failure"));
                    }
                    Ok(())
                },
            )
            .unwrap();
        assert!(cancelled.get());
        assert_eq!(outcome.dir, parent.join("alpha"));
        assert!(outcome.dir.join("SKILL.md").is_file());
        assert!(
            outcome
                .warnings
                .iter()
                .any(|warning| warning.contains("clean up published skill"))
        );
        assert!(matches!(
            store.peek(&stage.stage_id),
            Err(SkillMgrError::UnknownStageId(_))
        ));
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
