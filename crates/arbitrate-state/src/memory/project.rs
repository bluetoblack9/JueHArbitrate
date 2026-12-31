use std::collections::{HashMap, hash_map};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use arbitrate_core::paths::{Paths, ROOT_DIR_NAME, project_id};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::score::effective_half_life;
use super::types::{decode_json, is_json_object, read_json, read_optional_bytes, write_json};
use super::{
    ARCHIVE_STALE_PERSISTENCE_SECS, ARCHIVE_THRESHOLD, AUTO_PROMOTE_OBSERVATIONS,
    AUTO_PROMOTE_RECALLS, AUTO_SOURCED_GRACE_PERIOD_SECS, Entry, GC_ARCHIVE_REASON,
    GRACE_PERIOD_SECS, GcReport, IndexEntry, MAX_JSONL_LINE_BYTES, Manifest, MemoryError,
    ObserveStats, SCHEMA_VERSION, STALENESS_THRESHOLD, half_life_from_env, score,
};
use crate::fs_atomic::{
    BoundedReadError, atomic_write_bytes, ensure_private_dir, format_rfc3339_utc,
    read_lines_bounded, rename_with_retry, sha256_hex,
};

const MANIFEST: &str = "manifest.json";
const ACTIVE: &str = "memory.jsonl";
const HISTORY: &str = "archived.jsonl";
const STATS: &str = "observe-stats.json";
const WRITE_LOCK: &str = ".write.lock";
const INTENT: &str = ".archive-txn.json";
const ACTIVE_NEXT: &str = ".archive-active.next";
const HISTORY_NEXT: &str = ".archive-history.next";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObservationWrite {
    Saved,
    Confirmed,
    Skipped,
}

#[derive(Debug)]
pub struct ProjectMemory {
    id: String,
    dir: PathBuf,
    state: RwLock<ProjectState>,
}

#[derive(Debug)]
struct ProjectState {
    manifest: Manifest,
    entries: Vec<Entry>,
}

impl ProjectMemory {
    pub fn load_or_create(
        paths: &Paths,
        canonical_cwd: &Path,
        now: i64,
    ) -> Result<Self, MemoryError> {
        let id = resolve_memory_project_id(canonical_cwd);
        let dir = paths.projects().join(&id).join("memory");
        ensure_private_dir(&dir).map_err(|source| MemoryError::io(&dir, source))?;
        let _file_lock = lock_for_write(&dir)?;
        recover_archive(&dir)?;
        let abs_path = canonical_cwd.to_string_lossy().into_owned();
        let mut manifest = load_manifest(&dir, &id)?.unwrap_or_else(|| Manifest {
            schema_version: SCHEMA_VERSION,
            project_id: id.clone(),
            abs_path: String::new(),
            created_at: now,
            updated_at: now,
        });
        manifest.abs_path = abs_path;
        manifest.updated_at = now;
        let entries = load_active(&dir)?;
        write_json(&dir.join(MANIFEST), &manifest)?;

        let marker = marker_path(canonical_cwd);
        if read_project_id_marker(&marker).as_deref() != Some(id.as_str()) {
            let _ = atomic_write_bytes(&marker, format!("{id}\n").as_bytes(), false);
        }
        Ok(Self::new(id, dir, manifest, entries))
    }

    pub fn load_read_only(
        paths: &Paths,
        canonical_cwd: &Path,
    ) -> Result<Option<Self>, MemoryError> {
        let id = resolve_memory_project_id(canonical_cwd);
        let dir = paths.projects().join(&id).join("memory");
        Self::read_project(id, dir)
    }

    pub fn list_projects(paths: &Paths) -> Result<Vec<Self>, MemoryError> {
        Self::enumerate_projects(paths, false)
    }

    /// Lists readable projects, skipping damaged or unavailable project data.
    pub fn browse_projects(paths: &Paths) -> Result<Vec<Self>, MemoryError> {
        Self::enumerate_projects(paths, true)
    }

    fn enumerate_projects(
        paths: &Paths,
        skip_bad_projects: bool,
    ) -> Result<Vec<Self>, MemoryError> {
        let root = paths.projects();
        let dirs = match fs::read_dir(&root) {
            Ok(dirs) => dirs,
            Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(MemoryError::io(&root, source)),
        };
        let mut projects = Vec::new();
        for entry in dirs {
            let entry = entry.map_err(|source| MemoryError::io(&root, source))?;
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            if !is_valid_project_id(&id) {
                continue;
            }
            let entry_path = entry.path();
            let project = entry
                .file_type()
                .map_err(|source| MemoryError::io(&entry_path, source))
                .and_then(|file_type| {
                    if file_type.is_dir() {
                        Self::read_project(id, entry_path.join("memory"))
                    } else {
                        Ok(None)
                    }
                });
            match project {
                Ok(Some(project)) => projects.push(project),
                Ok(None) => {}
                Err(error) if !skip_bad_projects => return Err(error),
                Err(_) => {}
            }
        }
        projects.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        Ok(projects)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn memory_dir(&self) -> &Path {
        &self.dir
    }

    pub fn abs_path(&self) -> String {
        self.read_state().manifest.abs_path.clone()
    }

    pub fn manifest(&self) -> Manifest {
        self.read_state().manifest.clone()
    }

    pub fn save(&self) -> Result<(), MemoryError> {
        self.update(|state| {
            let path = self.dir.join(ACTIVE);
            let bytes = encode_entries(&path, &state.entries, 0)?;
            write_json(&self.dir.join(MANIFEST), &state.manifest)?;
            write_bytes(&path, &bytes)
        })
    }

    pub fn add(&self, entry: Entry, now: i64) -> Result<Entry, MemoryError> {
        self.add_if(entry, now, || true)
            .map(|entry| entry.expect("unconditional entry write"))
    }

    /// Rechecks the commit predicate under the project write lock immediately
    /// before replacing the active memory file.
    pub fn add_if(
        &self,
        entry: Entry,
        now: i64,
        can_commit: impl FnOnce() -> bool,
    ) -> Result<Option<Entry>, MemoryError> {
        if entry.name.is_empty() {
            return Err(MemoryError::EmptyName);
        }
        self.update(|state| {
            let slot = state.entries.iter().position(|old| old.name == entry.name);
            self.add_locked(state, slot, entry, now, can_commit)
        })
    }

    /// Writes an automatic observation only while the existing entry is unconfirmed.
    pub fn add_observation(
        &self,
        mut entry: Entry,
        now: i64,
        can_commit: impl FnOnce() -> bool,
    ) -> Result<ObservationWrite, MemoryError> {
        if entry.name.is_empty() {
            return Err(MemoryError::EmptyName);
        }
        entry.auto_sourced = true;
        entry.observe_count = 1;
        self.update(|state| {
            let slot = state.entries.iter().position(|old| old.name == entry.name);
            if slot.is_some_and(|slot| !state.entries[slot].auto_sourced) {
                return Ok(ObservationWrite::Confirmed);
            }
            match self.add_locked(state, slot, entry, now, can_commit)? {
                Some(_) => Ok(ObservationWrite::Saved),
                None => Ok(ObservationWrite::Skipped),
            }
        })
    }

    fn add_locked(
        &self,
        state: &mut ProjectState,
        slot: Option<usize>,
        mut entry: Entry,
        now: i64,
        can_commit: impl FnOnce() -> bool,
    ) -> Result<Option<Entry>, MemoryError> {
        let existing = slot.map(|slot| &state.entries[slot]);
        entry.schema_version = SCHEMA_VERSION;
        entry.updated_at = now;
        if entry.created_at == 0 {
            entry.created_at = existing.map_or(now, |old| old.created_at);
        }
        if entry.last_recalled_at == 0 {
            entry.last_recalled_at = entry.created_at;
        }
        if entry.auto_sourced {
            if let Some(old) = existing.filter(|old| old.auto_sourced) {
                entry.observe_count = old.observe_count.saturating_add(1);
            }
            if entry.observe_count >= AUTO_PROMOTE_OBSERVATIONS {
                entry.auto_sourced = false;
            }
        }

        let next_entries = state
            .entries
            .iter()
            .enumerate()
            .map(|(index, old)| if slot == Some(index) { &entry } else { old })
            .chain(slot.is_none().then_some(&entry));
        let path = self.dir.join(ACTIVE);
        let bytes = encode_entries(&path, next_entries, 0)?;
        if !can_commit() {
            return Ok(None);
        }
        write_bytes(&path, &bytes)?;
        if let Some(slot) = slot {
            state.entries[slot] = entry.clone();
        } else {
            state.entries.push(entry.clone());
        }
        Ok(Some(entry))
    }

    pub fn get(&self, name: &str) -> Option<Entry> {
        self.read_state()
            .entries
            .iter()
            .find(|entry| entry.name == name)
            .cloned()
    }

    pub fn remove(&self, name: &str) -> Result<bool, MemoryError> {
        self.update(|state| {
            let Some(index) = state.entries.iter().position(|entry| entry.name == name) else {
                return Ok(false);
            };
            state.entries.remove(index);
            self.write_active(state)?;
            Ok(true)
        })
    }

    pub fn archive(
        &self,
        name: &str,
        reason: Option<&str>,
        now: i64,
    ) -> Result<Entry, MemoryError> {
        self.update(|state| {
            let index = state
                .entries
                .iter()
                .position(|entry| entry.name == name)
                .ok_or_else(|| MemoryError::NotFound(name.to_owned()))?;
            let mut entry = state.entries.remove(index);
            let reason = reason
                .filter(|reason| !reason.trim().is_empty())
                .unwrap_or("manual");
            mark_archived(&mut entry, reason, now);
            archive_entries(&self.dir, &state.entries, std::slice::from_ref(&entry))?;
            Ok(entry)
        })
    }

    pub fn amend(&self, name: &str, append_content: &str, now: i64) -> Result<Entry, MemoryError> {
        self.edit_entry(name, |entry| {
            entry.content.push_str(&format!(
                "\n\n---\n{}\n\n{append_content}",
                format_rfc3339_utc(now)
            ));
            entry.updated_at = now;
            entry.last_recalled_at = now;
        })
    }

    pub fn touch_recall(&self, name: &str, now: i64) -> Result<Entry, MemoryError> {
        self.edit_entry(name, |entry| {
            entry.recall_count = entry.recall_count.saturating_add(1);
            entry.last_recalled_at = now;
            if entry.auto_sourced && entry.recall_count >= AUTO_PROMOTE_RECALLS {
                entry.auto_sourced = false;
            }
        })
    }

    pub fn index(&self) -> Vec<IndexEntry> {
        let mut index: Vec<_> = self
            .read_state()
            .entries
            .iter()
            .filter(|entry| !entry.is_stale())
            .map(|entry| IndexEntry {
                name: entry.name.clone(),
                tagline: entry.tagline.clone(),
            })
            .collect();
        index.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        index
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.read_state().entries.clone()
    }

    pub fn load_archived(&self) -> Result<Vec<Entry>, MemoryError> {
        with_read_lock(&self.dir, || read_entries(&self.dir.join(HISTORY)))
    }

    pub fn load_observe_stats(&self) -> Result<Option<ObserveStats>, MemoryError> {
        with_read_lock(&self.dir, || read_json(&self.dir.join(STATS)))
    }

    pub fn save_observe_stats(&self, stats: &ObserveStats) -> Result<(), MemoryError> {
        let _file_lock = lock_for_write(&self.dir)?;
        recover_archive(&self.dir)?;
        write_json(
            &self.dir.join(STATS),
            &ObserveStats {
                schema_version: SCHEMA_VERSION,
                ..stats.clone()
            },
        )
    }

    /// Adds the final counts from one observed session under the project write lock.
    pub fn record_observe_session(
        &self,
        seen: u64,
        saved: u64,
        now: i64,
    ) -> Result<(), MemoryError> {
        if seen == 0 {
            return Ok(());
        }
        let _file_lock = lock_for_write(&self.dir)?;
        recover_archive(&self.dir)?;
        let path = self.dir.join(STATS);
        let mut stats: ObserveStats = read_json(&path)?.unwrap_or(ObserveStats {
            schema_version: SCHEMA_VERSION,
            sessions_observed: 0,
            candidates_seen: 0,
            candidates_saved: 0,
            updated_at: now,
        });
        stats.sessions_observed = stats.sessions_observed.saturating_add(1);
        stats.candidates_seen = stats.candidates_seen.saturating_add(seen);
        stats.candidates_saved = stats.candidates_saved.saturating_add(saved);
        stats.updated_at = now;
        write_json(&path, &stats)
    }

    pub fn run_gc(&self, now: i64) -> Result<GcReport, MemoryError> {
        self.run_gc_with_half_life(now, half_life_from_env())
    }

    pub fn run_gc_with_half_life(
        &self,
        now: i64,
        half_life_secs: i64,
    ) -> Result<GcReport, MemoryError> {
        let half_life_secs = effective_half_life(half_life_secs);
        self.update(|state| {
            let mut report = GcReport {
                examined: state.entries.len(),
                skipped: 0,
                marked_stale: 0,
                unmarked_stale: 0,
                archived: 0,
                half_life_secs,
            };
            let mut archived = Vec::new();
            state.entries.retain_mut(|entry| {
                let age = now.saturating_sub(entry.created_at);
                if entry.pinned
                    || age < GRACE_PERIOD_SECS
                    || (entry.auto_sourced && age < AUTO_SOURCED_GRACE_PERIOD_SECS)
                {
                    report.skipped += 1;
                    return true;
                }
                let score = score(entry, now, half_life_secs);
                match entry.stale_since {
                    None if score < STALENESS_THRESHOLD => {
                        entry.stale_since = Some(now);
                        report.marked_stale += 1;
                    }
                    Some(_) if score >= STALENESS_THRESHOLD => {
                        entry.stale_since = None;
                        report.unmarked_stale += 1;
                    }
                    Some(since)
                        if score < ARCHIVE_THRESHOLD
                            && now.saturating_sub(since) >= ARCHIVE_STALE_PERSISTENCE_SECS =>
                    {
                        let mut entry = entry.clone();
                        mark_archived(&mut entry, GC_ARCHIVE_REASON, now);
                        archived.push(entry);
                        return false;
                    }
                    _ => {}
                }
                true
            });

            if !archived.is_empty() {
                archive_entries(&self.dir, &state.entries, &archived)?;
                report.archived = archived.len();
            } else if report.marked_stale > 0 || report.unmarked_stale > 0 {
                self.write_active(state)?;
            }
            Ok(report)
        })
    }

    fn new(id: String, dir: PathBuf, manifest: Manifest, entries: Vec<Entry>) -> Self {
        Self {
            id,
            dir,
            state: RwLock::new(ProjectState { manifest, entries }),
        }
    }

    fn read_project(id: String, dir: PathBuf) -> Result<Option<Self>, MemoryError> {
        let state = with_read_lock(&dir, || {
            let Some(manifest) = load_manifest(&dir, &id)? else {
                return Ok(None);
            };
            Ok(Some((manifest, load_active(&dir)?)))
        })?;
        Ok(state.map(|(manifest, entries)| Self::new(id, dir, manifest, entries)))
    }

    fn read_state(&self) -> RwLockReadGuard<'_, ProjectState> {
        self.state
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn write_state(&self) -> RwLockWriteGuard<'_, ProjectState> {
        self.state
            .write()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn update<T>(
        &self,
        update: impl FnOnce(&mut ProjectState) -> Result<T, MemoryError>,
    ) -> Result<T, MemoryError> {
        // Take the stable OS lock first. Never publish an in-memory snapshot as
        // the baseline because another handle may have committed since we read it.
        let _file_lock = lock_for_write(&self.dir)?;
        recover_archive(&self.dir)?;
        let mut state = self.write_state();
        let manifest = load_manifest(&self.dir, &self.id)?.ok_or_else(|| {
            let path = self.dir.join(MANIFEST);
            MemoryError::io(&path, io::ErrorKind::NotFound.into())
        })?;
        let mut fresh = ProjectState {
            manifest,
            entries: load_active(&self.dir)?,
        };
        let result = update(&mut fresh)?;
        *state = fresh;
        Ok(result)
    }

    fn edit_entry(&self, name: &str, edit: impl FnOnce(&mut Entry)) -> Result<Entry, MemoryError> {
        self.update(|state| {
            let entry = state
                .entries
                .iter_mut()
                .find(|entry| entry.name == name)
                .ok_or_else(|| MemoryError::NotFound(name.to_owned()))?;
            edit(entry);
            let result = entry.clone();
            self.write_active(state)?;
            Ok(result)
        })
    }

    fn write_active(&self, state: &ProjectState) -> Result<(), MemoryError> {
        let path = self.dir.join(ACTIVE);
        write_bytes(&path, &encode_entries(&path, &state.entries, 0)?)
    }
}

pub fn is_valid_project_id(id: &str) -> bool {
    is_lower_hex(id, 16)
}

fn is_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub fn parse_project_id_marker(bytes: &[u8]) -> Option<String> {
    let id = std::str::from_utf8(bytes.strip_suffix(b"\n")?).ok()?;
    is_valid_project_id(id).then(|| id.to_owned())
}

fn marker_path(canonical_cwd: &Path) -> PathBuf {
    canonical_cwd.join(ROOT_DIR_NAME).join("project-id")
}

fn read_project_id_marker(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(18)
        .read_to_end(&mut bytes)
        .ok()?;
    parse_project_id_marker(&bytes)
}

pub fn resolve_memory_project_id(canonical_cwd: &Path) -> String {
    read_project_id_marker(&marker_path(canonical_cwd)).unwrap_or_else(|| project_id(canonical_cwd))
}

fn lock_for_write(dir: &Path) -> Result<File, MemoryError> {
    let path = dir.join(WRITE_LOCK);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&path)
        .map_err(|source| MemoryError::io(&path, source))?;
    #[cfg(test)]
    tests::BEFORE_WRITE_LOCK.with(|probe| {
        if let Some(sender) = probe.take() {
            sender.send(()).unwrap();
        }
    });
    file.lock()
        .map_err(|source| MemoryError::io(&path, source))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|source| MemoryError::io(&path, source))?;
    }
    Ok(file)
}

fn lock_for_read(dir: &Path) -> Result<Option<File>, MemoryError> {
    let path = dir.join(WRITE_LOCK);
    let file = match OpenOptions::new().read(true).open(&path) {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(MemoryError::io(&path, source)),
    };
    file.lock_shared()
        .map_err(|source| MemoryError::io(&path, source))?;
    Ok(Some(file))
}

fn with_read_lock<T>(
    dir: &Path,
    mut read: impl FnMut() -> Result<T, MemoryError>,
) -> Result<T, MemoryError> {
    if let Some(_file_lock) = lock_for_read(dir)? {
        reject_intent(dir)?;
        return read();
    }

    let sampled = reject_intent(dir).and_then(|()| read());
    let intent_check = reject_intent(dir);
    if let Some(_file_lock) = lock_for_read(dir)? {
        // The first writer could have changed the files during the sample.
        reject_intent(dir)?;
        return read();
    }
    intent_check?;
    sampled
}

fn path_exists(path: &Path) -> Result<bool, MemoryError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(MemoryError::io(path, source)),
    }
}

fn reject_intent(dir: &Path) -> Result<(), MemoryError> {
    let path = dir.join(INTENT);
    if path_exists(&path)? {
        return Err(MemoryError::RecoveryRequired { path });
    }
    Ok(())
}

fn load_manifest(dir: &Path, id: &str) -> Result<Option<Manifest>, MemoryError> {
    let path = dir.join(MANIFEST);
    let manifest: Option<Manifest> = read_json(&path)?;
    if manifest
        .as_ref()
        .is_some_and(|manifest| manifest.project_id != id)
    {
        return Err(MemoryError::corrupt(
            &path,
            None,
            "project_id differs from the directory",
        ));
    }
    Ok(manifest)
}

fn load_active(dir: &Path) -> Result<Vec<Entry>, MemoryError> {
    let rows = read_entries(&dir.join(ACTIVE))?;
    let mut entries = Vec::with_capacity(rows.len());
    let mut positions = HashMap::with_capacity(rows.len());
    for entry in rows {
        // Match upstream's first insertion position and last payload for a repeated name.
        match positions.entry(entry.name.clone()) {
            hash_map::Entry::Occupied(position) => entries[*position.get()] = entry,
            hash_map::Entry::Vacant(position) => {
                position.insert(entries.len());
                entries.push(entry);
            }
        }
    }
    Ok(entries)
}

fn read_entries(path: &Path) -> Result<Vec<Entry>, MemoryError> {
    let lines = match read_lines_bounded(path, MAX_JSONL_LINE_BYTES) {
        Ok(lines) => lines,
        Err(BoundedReadError::Io(source)) if source.kind() == io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(BoundedReadError::Io(source)) => return Err(MemoryError::io(path, source)),
        Err(BoundedReadError::InvalidUtf8 { line_no }) => {
            return Err(MemoryError::corrupt(path, Some(line_no), "invalid UTF-8"));
        }
        Err(BoundedReadError::LineTooLong { line_no, limit }) => {
            return Err(MemoryError::LineTooLong {
                path: path.to_owned(),
                line: line_no,
                limit,
            });
        }
    };

    lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let line_no = index + 1;
            let entry: Entry = decode_json(path, Some(line_no), line.as_bytes())?;
            if entry.name.is_empty() {
                return Err(MemoryError::EmptyEntryName {
                    path: path.to_owned(),
                    line: line_no,
                });
            }
            Ok(entry)
        })
        .collect()
}

fn encode_entries<'entry>(
    path: &Path,
    entries: impl IntoIterator<Item = &'entry Entry>,
    preceding_lines: usize,
) -> Result<Vec<u8>, MemoryError> {
    let mut bytes = Vec::new();
    for (index, entry) in entries.into_iter().enumerate() {
        let line = preceding_lines + index + 1;
        let start = bytes.len();
        serde_json::to_writer(&mut bytes, entry)
            .map_err(|error| MemoryError::corrupt(path, Some(line), error.to_string()))?;
        if bytes.len() - start > MAX_JSONL_LINE_BYTES {
            return Err(MemoryError::LineTooLong {
                path: path.to_owned(),
                line,
                limit: MAX_JSONL_LINE_BYTES,
            });
        }
        bytes.push(b'\n');
    }
    Ok(bytes)
}

fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), MemoryError> {
    atomic_write_bytes(path, bytes, true).map_err(|source| MemoryError::io(path, source))
}

fn mark_archived(entry: &mut Entry, reason: &str, now: i64) {
    entry.archived_at = Some(now);
    entry.archive_reason = Some(reason.to_owned());
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveIntent {
    schema_version: u32,
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    active_old_sha: Option<String>,
    active_new_sha: String,
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    history_old_sha: Option<String>,
    history_new_sha: String,
}

impl ArchiveIntent {
    fn is_valid(&self) -> bool {
        self.schema_version == SCHEMA_VERSION
            && is_lower_hex(&self.active_new_sha, 64)
            && is_lower_hex(&self.history_new_sha, 64)
            && [&self.active_old_sha, &self.history_old_sha]
                .into_iter()
                .flatten()
                .all(|digest| is_lower_hex(digest, 64))
    }
}

fn file_digest(path: &Path) -> Result<Option<String>, MemoryError> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::NotFound && !path_exists(path)? => {
            return Ok(None);
        }
        Err(source) => return Err(MemoryError::io(path, source)),
    };
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).map_err(|source| MemoryError::io(path, source))?;
    Ok(Some(format!("{:x}", hasher.finalize())))
}

fn archive_entries(dir: &Path, active: &[Entry], archived: &[Entry]) -> Result<(), MemoryError> {
    let active_path = dir.join(ACTIVE);
    let history_path = dir.join(HISTORY);
    let active_new = encode_entries(&active_path, active, 0)?;
    let history_lines = read_entries(&history_path)?.len();
    let history_append = encode_entries(&history_path, archived, history_lines)?;
    let history_old = read_optional_bytes(&history_path)?;

    let history_old_sha = history_old.as_deref().map(sha256_hex);
    let mut history_new = history_old.unwrap_or_default();
    if !history_new.is_empty() && !history_new.ends_with(b"\n") {
        history_new.push(b'\n');
    }
    history_new.extend(history_append);

    let intent = ArchiveIntent {
        schema_version: SCHEMA_VERSION,
        active_old_sha: file_digest(&active_path)?,
        active_new_sha: sha256_hex(&active_new),
        history_old_sha,
        history_new_sha: sha256_hex(&history_new),
    };
    let active_next = dir.join(ACTIVE_NEXT);
    let history_next = dir.join(HISTORY_NEXT);
    let intent_path = dir.join(INTENT);
    if let Err(error) = write_bytes(&active_next, &active_new)
        .and_then(|()| write_bytes(&history_next, &history_new))
        .and_then(|()| write_json(&intent_path, &intent))
    {
        let _ = fs::remove_file(active_next);
        let _ = fs::remove_file(history_next);
        return Err(error);
    }
    recover_archive(dir)
}

fn recover_archive(dir: &Path) -> Result<(), MemoryError> {
    let path = dir.join(INTENT);
    if !path_exists(&path)? {
        return Ok(());
    }
    let invalid = || MemoryError::RecoveryRequired { path: path.clone() };
    let bytes = fs::read(&path).map_err(|source| MemoryError::io(&path, source))?;
    if !is_json_object(&bytes) {
        return Err(invalid());
    }
    let intent: ArchiveIntent = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if !intent.is_valid() {
        return Err(invalid());
    }

    let sides = [
        (
            HISTORY,
            HISTORY_NEXT,
            intent.history_old_sha.as_deref(),
            intent.history_new_sha.as_str(),
        ),
        (
            ACTIVE,
            ACTIVE_NEXT,
            intent.active_old_sha.as_deref(),
            intent.active_new_sha.as_str(),
        ),
    ];
    let mut pending = Vec::new();
    for (target, next, old, new) in sides {
        let target = dir.join(target);
        let current = file_digest(&target).map_err(|_| invalid())?;
        if current.as_deref() == Some(new) {
            continue;
        }
        let next = dir.join(next);
        if current.as_deref() != old
            || file_digest(&next).map_err(|_| invalid())?.as_deref() != Some(new)
        {
            return Err(invalid());
        }
        pending.push((next, target));
    }

    // Never publish one side before verifying that both sides can be completed.
    for (next, target) in pending {
        publish_archive_file(&next, &target).map_err(|source| MemoryError::io(&target, source))?;
    }
    fs::remove_file(&path).map_err(|source| MemoryError::io(&path, source))
}

fn publish_archive_file(next: &Path, target: &Path) -> io::Result<()> {
    #[cfg(test)]
    if tests::FAIL_PUBLISH
        .with(|failure| target.file_name().and_then(|name| name.to_str()) == failure.get())
    {
        return Err(io::Error::other("injected archive publish failure"));
    }
    rename_with_retry(next, target)
}

#[cfg(test)]
mod tests;
