use std::fs::{self, DirBuilder};
use std::io;
use std::path::{Path, PathBuf};

use crate::fs_atomic::{atomic_write_bytes, ensure_private_dir, remove_dir_all_force};
use crate::skill;

use super::manage::resolve_parent;
use super::{
    CreateOptions, CreateResult, SkillMgrError, WriteProjectOptions, io_at, require_skill_name,
};

pub fn create(opts: &CreateOptions) -> Result<CreateResult, SkillMgrError> {
    require_skill_name(&opts.name)?;
    let description = opts
        .description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if description.is_empty() {
        return Err(SkillMgrError::InvalidInput(
            "skill description is required".into(),
        ));
    }
    let parent = match &opts.into {
        Some(path) => std::path::absolute(path).map_err(|err| io_at(path, err))?,
        None => resolve_parent(
            opts.project,
            opts.project_dir.as_deref(),
            opts.user_dir.as_deref(),
        )?,
    };
    let private = !opts.project && opts.into.is_none();
    let name = &opts.name;
    let markdown = format!(
        r#"---
name: {name}
description: |-
  {description}
version: 0.1.0
---

# {name}

## When to use this skill

TODO: Describe the requests that should trigger this skill.

## Steps

1. TODO: Describe the first step.
2. TODO: Add any follow-up steps.

## References

- [Example reference](references/example.md)
"#
    );
    let readme = format!(
        r#"# {name}

{description}

## Layout

- `SKILL.md` is the skill entry point.
- `references/` holds documentation the agent can read on demand.

## Install

```bash
arbitrate skill install ./{name}
```
"#
    );
    ensure_parent(&parent, private).map_err(|err| io_at(&parent, err))?;
    let dir = parent.join(name);
    write_new_package(&dir, private, || {
        let references = dir.join("references");
        write_file(&dir.join("SKILL.md"), markdown.as_bytes(), private)?;
        ensure_parent(&references, private).map_err(|err| io_at(&references, err))?;
        write_file(&references.join(".gitkeep"), b"", private)?;
        write_file(&dir.join("README.md"), readme.as_bytes(), private)
    })?;
    Ok(CreateResult {
        name: opts.name.clone(),
        dir,
    })
}

pub fn write_project_skill(opts: &WriteProjectOptions) -> Result<PathBuf, SkillMgrError> {
    require_skill_name(&opts.name)?;
    let parsed = skill::parse(&opts.md, "project-skill")
        .map_err(|err| SkillMgrError::InvalidSkill(err.to_string()))?;
    if parsed.name != opts.name {
        return Err(SkillMgrError::NameMismatch {
            expected: opts.name.clone(),
            actual: parsed.name,
        });
    }

    let parent = resolve_parent(true, opts.project_dir.as_deref(), None)?;
    ensure_parent(&parent, false).map_err(|err| io_at(&parent, err))?;
    let dir = parent.join(&opts.name);
    write_new_package(&dir, false, || {
        write_file(&dir.join("SKILL.md"), &opts.md, false)
    })?;
    Ok(dir)
}

fn ensure_parent(path: &Path, private: bool) -> io::Result<()> {
    if private {
        ensure_private_dir(path)
    } else {
        fs::create_dir_all(path)
    }
}

pub(super) fn write_new_package(
    path: &Path,
    _private: bool,
    write: impl FnOnce() -> Result<(), SkillMgrError>,
) -> Result<(), SkillMgrError> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(if _private { 0o700 } else { 0o755 });
    }
    // Exclusive creation treats any occupied entry, including a dangling symlink, as a conflict.
    match builder.recursive(false).create(path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            return Err(SkillMgrError::AlreadyExists(path.to_owned()));
        }
        Err(err) => return Err(io_at(path, err)),
    }
    let result = write();
    if result.is_err() {
        let _ = remove_dir_all_force(path);
    }
    result
}

pub(super) fn write_file(path: &Path, data: &[u8], private: bool) -> Result<(), SkillMgrError> {
    atomic_write_bytes(path, data, private).map_err(|err| io_at(path, err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_package_write_removes_the_partial_directory_and_can_retry() {
        let target = std::env::temp_dir().join(format!(
            "arbitrate-package-test-{}",
            crate::fs_atomic::opaque_hex_token_32().unwrap()
        ));

        let markdown = target.join("SKILL.md");
        let sidecar = target.join(".distill.json");
        let result = write_new_package(&target, true, || {
            write_file(&markdown, b"partial package", true)?;
            fs::create_dir(&sidecar).map_err(|err| io_at(&sidecar, err))?;
            // An ordinary file cannot replace a directory at the atomic publish step.
            write_file(&sidecar, b"{}", true)
        });
        let target_survived = target.exists();
        let _ = remove_dir_all_force(&target);
        assert!(
            matches!(result, Err(SkillMgrError::Io { path: Some(path), .. }) if path == sidecar)
        );
        assert!(!target_survived, "partial package remained on disk");

        write_new_package(&target, true, || write_file(&markdown, b"retry", true)).unwrap();
        let bytes = fs::read(&markdown);
        let _ = remove_dir_all_force(&target);
        assert_eq!(bytes.unwrap(), b"retry");
    }
}
