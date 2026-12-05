use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::fs_atomic::{ensure_private_dir, remove_dir_all_force, unix_now_secs};
use crate::skill;

use super::create::{write_file, write_new_package};
use super::{
    DEFAULT_DRAFT_TTL_SECS, DEFAULT_MAX_DRAFTS, DRAFT_SIDECAR_NAME, DRAFT_STATUS_NO_SIDECAR,
    DRAFT_STATUS_REVIEWABLE, DRAFT_STATUS_WEAK, DRAFTS_DIR_NAME, DraftDetail, DraftInfo,
    DraftSidecar, DraftSource, FilterTraceEntry, SkillMgrError, io_at, is_link, require_skill_name,
};

const DRAFT_SCHEMA_VERSION: u32 = 1;
const DEFAULT_SCOPE: &str = "project";
const DRAFT_MARKDOWN: &str = "SKILL.md";
const DRAFT_LOCK: &str = ".drafts.lock";

pub struct DraftStore {
    user_dir: PathBuf,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl DraftStore {
    pub fn new(user_dir: PathBuf, clock: Option<Arc<dyn Fn() -> i64 + Send + Sync>>) -> Self {
        Self {
            user_dir,
            clock: clock.unwrap_or_else(|| Arc::new(unix_now_secs)),
        }
    }

    pub fn drafts_dir(&self) -> PathBuf {
        self.user_dir.join(DRAFTS_DIR_NAME)
    }

    pub fn write_draft(&self, md: &[u8], mut side: DraftSidecar) -> Result<PathBuf, SkillMgrError> {
        let parsed = skill::parse(md, "draft")
            .map_err(|err| SkillMgrError::InvalidSkill(err.to_string()))?;
        require_skill_name(&parsed.name)?;

        let root = self.drafts_dir();
        let dir = root.join(parsed.name);
        let path = dir.join(DRAFT_SIDECAR_NAME);
        if side.schema_version == 0 {
            side.schema_version = DRAFT_SCHEMA_VERSION;
        }
        check_version(&path, &side)?;
        if side.status.is_empty() {
            side.status = DRAFT_STATUS_REVIEWABLE.into();
        }
        if side.recurrence == 0 {
            side.recurrence = 1;
        }
        if side.suggested_scope.is_empty() {
            side.suggested_scope = DEFAULT_SCOPE.into();
        }
        let now = (self.clock)();
        if side.created_at == 0 {
            side.created_at = now;
        }
        side.updated_at = now;

        let contents = encode_sidecar(&path, &side)?;
        checked_directory(&root)?;
        ensure_private_dir(&root).map_err(|err| io_at(&root, err))?;
        let _guard = lock_root(&root)?;
        write_new_package(&dir, true, || {
            write_file(&dir.join(DRAFT_MARKDOWN), md, true)?;
            write_file(&path, &contents, true)
        })?;
        Ok(dir)
    }

    pub fn list_all_drafts(&self) -> Result<Vec<DraftInfo>, SkillMgrError> {
        Ok(collect_drafts(&self.drafts_dir())?
            .into_iter()
            .map(|(info, _)| info)
            .collect())
    }

    pub fn list_drafts(&self) -> Result<Vec<DraftInfo>, SkillMgrError> {
        let mut drafts = self.list_all_drafts()?;
        drafts.retain(|draft| draft.status != DRAFT_STATUS_WEAK);
        Ok(drafts)
    }

    pub fn read_draft(&self, name: &str) -> Result<DraftDetail, SkillMgrError> {
        require_skill_name(name)?;
        let root = self.drafts_dir();
        let dir = existing_draft(&root, name)?;
        let path = dir.join(DRAFT_MARKDOWN);
        let md = read_regular_file(&path).map_err(|err| io_at(&path, err))?;
        let side = read_sidecar(&dir.join(DRAFT_SIDECAR_NAME))
            .ok()
            .map(|(side, _)| side);
        let info = draft_info(name.to_owned(), dir, side.as_ref(), &md);
        Ok(DraftDetail { info, md, side })
    }

    pub fn delete_draft(&self, name: &str) -> Result<PathBuf, SkillMgrError> {
        require_skill_name(name)?;
        let root = self.drafts_dir();
        if !checked_directory(&root)? {
            return Err(SkillMgrError::NotFound(name.to_owned()));
        }
        let _guard = lock_root(&root)?;
        let dir = existing_draft(&root, name)?;
        remove_dir_all_force(&dir).map_err(|err| io_at(&dir, err))?;
        Ok(dir)
    }

    pub fn strengthen_draft(
        &self,
        name: &str,
        src: DraftSource,
        extra_evidence: &[String],
        extra_trace: &[FilterTraceEntry],
    ) -> Result<DraftSidecar, SkillMgrError> {
        require_skill_name(name)?;
        let root = self.drafts_dir();
        if !checked_directory(&root)? {
            return Err(SkillMgrError::NotFound(name.to_owned()));
        }
        let _guard = lock_root(&root)?;
        let dir = existing_draft(&root, name)?;
        let path = dir.join(DRAFT_SIDECAR_NAME);
        let (mut side, mut raw) = read_sidecar(&path)?;
        if !src.session_id.is_empty()
            && side
                .sources
                .iter()
                .any(|entry| entry.session_id == src.session_id)
        {
            return Ok(side);
        }

        side.recurrence = side
            .recurrence
            .checked_add(1)
            .ok_or_else(|| invalid_sidecar(&path, "recurrence overflow"))?;
        raw.insert("recurrence".into(), side.recurrence.into());

        append_records(&path, &mut raw, "sources", std::slice::from_ref(&src))?;
        append_records(&path, &mut raw, "evidence", extra_evidence)?;
        append_records(&path, &mut raw, "filter_trace", extra_trace)?;
        side.sources.push(src);
        side.evidence.extend_from_slice(extra_evidence);
        side.filter_trace.extend_from_slice(extra_trace);

        if side.recurrence >= 2 {
            side.status = DRAFT_STATUS_REVIEWABLE.into();
            raw.insert("status".into(), side.status.clone().into());
        }
        let mut project_ids = side
            .sources
            .iter()
            .map(|entry| &entry.project_id)
            .filter(|id| !id.is_empty());
        if let Some(first) = project_ids.next()
            && project_ids.any(|id| id != first)
        {
            side.suggested_scope = "user".into();
            raw.insert(
                "suggested_scope".into(),
                side.suggested_scope.clone().into(),
            );
        }
        side.updated_at = (self.clock)();
        raw.insert("updated_at".into(), side.updated_at.into());
        write_file(&path, &encode_sidecar(&path, &raw)?, true)?;
        Ok(side)
    }

    pub fn gc_drafts(
        &self,
        now: i64,
        ttl_secs: i64,
        max_drafts: usize,
    ) -> Result<Vec<String>, SkillMgrError> {
        let root = self.drafts_dir();
        if !checked_directory(&root)? {
            return Ok(Vec::new());
        }
        let _guard = lock_root(&root)?;
        let ttl_secs = if ttl_secs > 0 {
            ttl_secs
        } else {
            DEFAULT_DRAFT_TTL_SECS
        };
        let max_drafts = if max_drafts > 0 {
            max_drafts
        } else {
            DEFAULT_MAX_DRAFTS
        };

        let mut removed = Vec::new();
        let mut retained = Vec::new();
        for (draft, updated_at) in collect_drafts(&root)? {
            let timestamp = updated_at
                .filter(|time| *time != 0)
                .unwrap_or(draft.created_at);
            if timestamp != 0 && now.saturating_sub(timestamp) > ttl_secs {
                if remove_dir_all_force(&draft.dir).is_ok() {
                    removed.push(draft.name);
                }
            } else {
                retained.push(draft);
            }
        }

        let excess = retained.len().saturating_sub(max_drafts);
        for draft in retained.into_iter().take(excess) {
            if remove_dir_all_force(&draft.dir).is_ok() {
                removed.push(draft.name);
            }
        }
        Ok(removed)
    }
}

fn collect_drafts(root: &Path) -> Result<Vec<(DraftInfo, Option<i64>)>, SkillMgrError> {
    if !checked_directory(root)? {
        return Ok(Vec::new());
    }
    let mut drafts = Vec::new();
    for entry in fs::read_dir(root).map_err(|err| io_at(root, err))? {
        let entry = entry.map_err(|err| io_at(root, err))?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if require_skill_name(&name).is_err() {
            continue;
        }
        let dir = entry.path();
        match fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => {}
            Ok(_) => continue,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(io_at(&dir, err)),
        }
        let side = read_sidecar(&dir.join(DRAFT_SIDECAR_NAME))
            .ok()
            .map(|(side, _)| side);
        let updated_at = side.as_ref().map(|side| side.updated_at);
        let markdown = read_regular_file(&dir.join(DRAFT_MARKDOWN)).unwrap_or_default();
        drafts.push((draft_info(name, dir, side.as_ref(), &markdown), updated_at));
    }
    drafts.sort_by(|(first, _), (second, _)| {
        first
            .created_at
            .cmp(&second.created_at)
            .then_with(|| first.name.cmp(&second.name))
    });
    Ok(drafts)
}

fn draft_info(
    name: String,
    dir: PathBuf,
    side: Option<&DraftSidecar>,
    markdown: &[u8],
) -> DraftInfo {
    DraftInfo {
        name,
        dir,
        status: side
            .map_or(DRAFT_STATUS_NO_SIDECAR, |side| &side.status)
            .to_owned(),
        recurrence: side.map_or(0, |side| side.recurrence),
        suggested_scope: side
            .map_or(DEFAULT_SCOPE, |side| &side.suggested_scope)
            .to_owned(),
        created_at: side.map_or(0, |side| side.created_at),
        sources: side.map_or_else(Vec::new, |side| side.sources.clone()),
        filter_trace: side.map_or_else(Vec::new, |side| side.filter_trace.clone()),
        description: skill::parse(markdown, "draft")
            .map_or_else(|_| String::new(), |parsed| parsed.description),
    }
}

fn existing_draft(root: &Path, name: &str) -> Result<PathBuf, SkillMgrError> {
    let dir = root.join(name);
    if !checked_directory(root)? || !checked_directory(&dir)? {
        return Err(SkillMgrError::NotFound(name.to_owned()));
    }
    Ok(dir)
}

fn checked_directory(path: &Path) -> Result<bool, SkillMgrError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => Ok(true),
        Ok(_) => Err(io_at(
            path,
            io::Error::new(io::ErrorKind::InvalidInput, "expected a real directory"),
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(io_at(path, err)),
    }
}

fn open_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(crate::assets::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

fn require_regular_file(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    Ok(())
}

fn lock_root(root: &Path) -> Result<File, SkillMgrError> {
    let path = root.join(DRAFT_LOCK);
    let mut options = open_options();
    let file = options
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|err| io_at(&path, err))?;
    require_regular_file(&file).map_err(|err| io_at(&path, err))?;
    file.lock().map_err(|err| io_at(&path, err))?;
    Ok(file)
}

fn read_regular_file(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = open_options().open(path)?;
    require_regular_file(&file)?;
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)?;
    Ok(contents)
}

fn read_sidecar(path: &Path) -> Result<(DraftSidecar, Map<String, Value>), SkillMgrError> {
    let bytes = match read_regular_file(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(SkillMgrError::MissingSidecar(path.to_owned()));
        }
        Err(err) => return Err(invalid_sidecar(path, err.to_string())),
    };
    // Deserialize directly to retain duplicate-field detection, and keep the raw object
    // so a strengthening round can preserve fields from newer writers.
    let side: DraftSidecar =
        serde_json::from_slice(&bytes).map_err(|err| invalid_sidecar(path, err.to_string()))?;
    check_version(path, &side)?;
    let raw: Value =
        serde_json::from_slice(&bytes).map_err(|err| invalid_sidecar(path, err.to_string()))?;
    let Value::Object(raw) = raw else {
        return Err(invalid_sidecar(path, "expected a JSON object"));
    };
    for key in ["sources", "filter_trace"] {
        if let Some(Value::Array(entries)) = raw.get(key)
            && entries.iter().any(|entry| !entry.is_object())
        {
            return Err(invalid_sidecar(
                path,
                format!("{key} entries must be objects"),
            ));
        }
    }
    if raw
        .get("generator")
        .is_some_and(|value| !value.is_null() && !value.is_object())
    {
        return Err(invalid_sidecar(path, "generator must be an object or null"));
    }
    Ok((side, raw))
}

fn check_version(path: &Path, side: &DraftSidecar) -> Result<(), SkillMgrError> {
    if side.schema_version != DRAFT_SCHEMA_VERSION {
        return Err(invalid_sidecar(
            path,
            format!("unknown schema version {}", side.schema_version),
        ));
    }
    Ok(())
}

fn invalid_sidecar(path: &Path, detail: impl Into<String>) -> SkillMgrError {
    SkillMgrError::InvalidSidecar {
        path: path.to_owned(),
        detail: detail.into(),
    }
}

fn encode_sidecar(path: &Path, value: &impl Serialize) -> Result<Vec<u8>, SkillMgrError> {
    let mut contents =
        serde_json::to_vec_pretty(value).map_err(|err| invalid_sidecar(path, err.to_string()))?;
    contents.push(b'\n');
    Ok(contents)
}

fn append_records<T: Serialize>(
    path: &Path,
    raw: &mut Map<String, Value>,
    key: &str,
    additions: &[T],
) -> Result<(), SkillMgrError> {
    if additions.is_empty() {
        return Ok(());
    }
    let array = raw.entry(key).or_insert_with(|| Value::Array(Vec::new()));
    let Value::Array(entries) = array else {
        return Err(invalid_sidecar(path, format!("{key} must be an array")));
    };
    for addition in additions {
        entries.push(
            serde_json::to_value(addition).map_err(|err| invalid_sidecar(path, err.to_string()))?,
        );
    }
    Ok(())
}
