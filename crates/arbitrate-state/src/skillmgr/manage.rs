use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use arbitrate_core::paths::{Paths, ROOT_DIR_NAME};

use crate::fs_atomic::remove_entry_force;
use crate::skill::{
    INSTALL_SIDECAR_NAME, InstallRecord, SkillError, SkillType, is_valid_skill_name, load_builtins,
    read_install_record_strict,
};

use super::stage::TargetLock;
use super::{
    CommitOptions, InstallOptions, InstallResult, SkillMgrError, SourceType, StageOptions,
    StageStore, UninstallOptions, UninstallResult, UpdateAllOptions, UpdateOptions, UpdateResult,
    io_at, is_link, require_skill_name,
};

pub(super) const INSTALL_PENDING_SUFFIX: &str = ".install-pending.json";

pub fn resolve_install_target(
    name: &str,
    project: bool,
    project_dir: Option<&Path>,
    user_dir: Option<&Path>,
) -> Result<PathBuf, SkillMgrError> {
    require_skill_name(name)?;
    Ok(resolve_parent(project, project_dir, user_dir)?.join(name))
}

pub(super) fn resolve_parent(
    project: bool,
    project_dir: Option<&Path>,
    user_dir: Option<&Path>,
) -> Result<PathBuf, SkillMgrError> {
    if project {
        let base = project_dir.unwrap_or_else(|| Path::new("."));
        let absolute = std::path::absolute(base).map_err(|source| io_at(base, source))?;
        return Ok(absolute.join(ROOT_DIR_NAME).join("skills"));
    }
    match user_dir {
        Some(path) => Ok(path.to_owned()),
        None => Paths::resolve()
            .map(|paths| paths.user_skills())
            .map_err(|err| SkillMgrError::InvalidInput(err.to_string())),
    }
}

pub fn install(opts: &InstallOptions) -> Result<InstallResult, SkillMgrError> {
    if let Some(name) = &opts.stage.name {
        require_skill_name(name)?;
    }
    // For an inferred name, staging must finish before we know which target to lock.
    let stages = StageStore::new();
    let preview = stages.stage(&opts.stage)?;
    stages.commit(
        &preview.stage_id,
        &CommitOptions {
            project: opts.project,
            project_dir: opts.project_dir.clone(),
            user_dir: opts.user_dir.clone(),
            force: opts.force,
            now: opts.now,
            preserve_installed_at: opts.preserve_installed_at,
            ..CommitOptions::default()
        },
    )
}

pub fn uninstall(opts: &UninstallOptions<'_>) -> Result<UninstallResult, SkillMgrError> {
    let name = &opts.name;
    require_skill_name(name)?;
    if load_builtins().get(name).is_some()
        || opts
            .builtins
            .and_then(|set| set.get(name))
            .is_some_and(|skill| skill.kind == SkillType::Builtin)
    {
        return Err(SkillMgrError::BuiltinProtected(name.clone()));
    }

    let parent = resolve_parent(false, None, opts.user_dir.as_deref())?;
    let lock = TargetLock::open(&parent, name, true, false)?;
    lock.recover()?;
    let single = lock.target.with_extension("md");
    for path in [&lock.target, &single] {
        match fs::symlink_metadata(path) {
            Ok(_) => {
                remove_entry_force(path).map_err(|source| io_at(path, source))?;
                return Ok(UninstallResult {
                    name: name.clone(),
                    path: path.clone(),
                });
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(io_at(path, err)),
        }
    }
    Err(SkillMgrError::NotFound(name.clone()))
}

pub fn update(opts: &UpdateOptions) -> Result<UpdateResult, SkillMgrError> {
    require_skill_name(&opts.name)?;
    let parent = resolve_parent(false, None, opts.user_dir.as_deref())?;
    update_in(&parent, opts)
}

fn update_in(parent: &Path, opts: &UpdateOptions) -> Result<UpdateResult, SkillMgrError> {
    let lock = TargetLock::open(parent, &opts.name, true, false)?;
    lock.recover()?;
    let (record, source_type) = read_record(&lock.target, &opts.name)?;
    let stages = StageStore::new();
    let preview = stages.stage(&StageOptions {
        source: record.source,
        source_type,
        name: Some(record.name),
        subpath: record.subpath,
        sha256: record.sha256,
        tarball_fetcher: opts.tarball_fetcher.clone(),
        git_fetcher: opts.git_fetcher.clone(),
    })?;
    let result = stages.commit_locked(
        &preview.stage_id,
        &CommitOptions {
            force: true,
            now: opts.now,
            preserve_installed_at: Some(record.installed_at),
            ..CommitOptions::default()
        },
        &lock,
    )?;
    Ok(UpdateResult {
        name: result.name,
        path: Some(result.dir),
        error: None,
        warnings: result.warnings,
    })
}

fn read_record(target: &Path, name: &str) -> Result<(InstallRecord, SourceType), SkillMgrError> {
    let sidecar = target.join(INSTALL_SIDECAR_NAME);
    let invalid = |detail| SkillMgrError::InvalidSidecar {
        path: sidecar.clone(),
        detail,
    };
    let metadata = match fs::symlink_metadata(target) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(SkillMgrError::NotFound(name.to_owned()));
        }
        Err(err) => return Err(io_at(target, err)),
    };
    if is_link(&metadata) {
        return Err(invalid("expected a real skill directory".to_owned()));
    }
    if !metadata.is_dir() {
        return Err(SkillMgrError::NotFound(name.to_owned()));
    }

    match fs::symlink_metadata(&sidecar) {
        Ok(metadata) if metadata.is_file() && !is_link(&metadata) => {}
        Ok(_) => return Err(invalid("expected a regular install record file".to_owned())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(SkillMgrError::MissingSidecar(sidecar));
        }
        Err(err) => return Err(io_at(&sidecar, err)),
    }
    let record = read_install_record_strict(&sidecar).map_err(|err| match err {
        SkillError::Io { path, source } if source.kind() == io::ErrorKind::NotFound => {
            SkillMgrError::MissingSidecar(path)
        }
        SkillError::Io { path, source } => io_at(&path, source),
        SkillError::InvalidInstallSidecar { path, detail } => {
            SkillMgrError::InvalidSidecar { path, detail }
        }
        other => invalid(other.to_string()),
    })?;
    if record.name != name {
        return Err(invalid(format!(
            "recorded name {:?} does not match {name:?}",
            record.name,
        )));
    }
    let source_type = match record.source_type.as_str() {
        "local" => SourceType::Local,
        "git" => SourceType::Git,
        "https" => SourceType::Https,
        other => return Err(invalid(format!("invalid source_type {other:?}"))),
    };
    Ok((record, source_type))
}

pub fn update_all(opts: &UpdateAllOptions) -> Result<Vec<UpdateResult>, SkillMgrError> {
    let parent = resolve_parent(false, None, opts.user_dir.as_deref())?;
    let entries = match fs::read_dir(&parent) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(io_at(&parent, err)),
    };
    let mut candidates = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|source| io_at(&parent, source))?;
        let filename = entry.file_name();
        let Some(filename) = filename.to_str() else {
            continue;
        };
        if let Some(name) = filename
            .strip_prefix('.')
            .and_then(|name| name.strip_suffix(INSTALL_PENDING_SUFFIX))
            .filter(|name| is_valid_skill_name(name))
        {
            candidates.insert(name.to_owned(), true);
        } else if is_valid_skill_name(filename)
            && entry
                .file_type()
                .map_err(|source| io_at(&entry.path(), source))?
                .is_dir()
        {
            candidates.entry(filename.to_owned()).or_insert(false);
        }
    }

    let mut results = Vec::new();
    for (name, found_intent) in candidates {
        let options = UpdateOptions {
            name,
            user_dir: None,
            tarball_fetcher: opts.tarball_fetcher.clone(),
            git_fetcher: opts.git_fetcher.clone(),
            now: opts.now,
        };
        match update_in(&parent, &options) {
            Ok(result) => results.push(result),
            Err(SkillMgrError::MissingSidecar(_) | SkillMgrError::NotFound(_)) if !found_intent => {
            }
            Err(error) => results.push(UpdateResult {
                name: options.name,
                path: None,
                error: Some(error),
                warnings: Vec::new(),
            }),
        }
    }
    Ok(results)
}
