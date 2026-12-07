//! Append-only skill call and distillation telemetry.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::fs_atomic::ensure_private_dir;
use crate::skill::SkillSet;

pub const SCHEMA_VERSION: u32 = 1;
pub const PROVIDER_DISTILL_AUTO: &str = "distill-auto";
pub const MAX_ENTRY_BYTES: usize = 3072;
pub const FUNNEL_STAGE_ORDER: &[&str] = &["L0", "L1", "shape", "evidence", "L2", "L3", "L4"];

#[derive(Debug)]
pub enum StatsError {
    InvalidSchemaVersion(u32),
    EmptySkill,
    EntryTooLarge { bytes: usize, limit: usize },
    Serialize(serde_json::Error),
    Io(io::Error),
}

impl fmt::Display for StatsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSchemaVersion(version) => {
                write!(f, "unsupported skill stats schema version {version}")
            }
            Self::EmptySkill => f.write_str("skill stats entry has an empty skill name"),
            Self::EntryTooLarge { bytes, limit } => {
                write!(f, "skill stats entry is {bytes} bytes (limit {limit})")
            }
            Self::Serialize(source) => write!(f, "could not serialize skill stats entry: {source}"),
            Self::Io(source) => write!(f, "skill stats I/O failed: {source}"),
        }
    }
}

impl std::error::Error for StatsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Serialize(source) => Some(source),
            Self::Io(source) => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for StatsError {
    fn from(source: io::Error) -> Self {
        Self::Io(source)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsEntry {
    pub schema_version: u32,
    pub ts: i64,
    pub skill: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stage: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verdict: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatsReadReport {
    pub entries: Vec<StatsEntry>,
    pub corrupt_lines: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillCallAgg {
    pub count: u64,
    pub last_used: i64,
    pub top_model: String,
    pub top_provider: String,
    pub models: BTreeMap<String, u64>,
    pub providers: BTreeMap<String, u64>,
}

pub type FunnelAgg = BTreeMap<String, BTreeMap<String, u64>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleSkillRow {
    pub name: String,
    pub source: String,
    pub last_used: Option<i64>,
}

pub struct StatsWriter {
    path: PathBuf,
    append_lock: Mutex<()>,
}

impl StatsWriter {
    /// Constructs a writer without touching the filesystem.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            append_lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&self, entry: StatsEntry) -> Result<(), StatsError> {
        validate(&entry)?;
        let mut line = serde_json::to_vec(&entry).map_err(StatsError::Serialize)?;
        line.push(b'\n');
        check_length(line.len())?;

        let _guard = self
            .append_lock
            .lock()
            .map_err(|_| io::Error::other("skill stats writer lock poisoned"))?;
        let lock_path = sidecar_path(&self.path)?;
        if let Some(parent) = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
        {
            ensure_private_dir(parent)?;
        }
        // Windows requires a handle with both read and write access for this lock.
        let lock = private_open_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lock.lock()?;

        let mut file = private_open_options()
            .append(true)
            .create(true)
            .open(&self.path)?;
        if file.metadata()?.len() > 0 {
            let mut existing = File::open(&self.path)?;
            existing.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            existing.read_exact(&mut last)?;
            if last != [b'\n'] {
                // End the old row before appending. The separator belongs to that row.
                line.insert(0, b'\n');
            }
        }
        loop {
            match file.write(&line) {
                Ok(bytes) if bytes == line.len() => return Ok(()),
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "short skill stats append",
                    )
                    .into());
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            }
        }
    }
}

fn validate(entry: &StatsEntry) -> Result<(), StatsError> {
    if entry.schema_version != SCHEMA_VERSION {
        return Err(StatsError::InvalidSchemaVersion(entry.schema_version));
    }
    if entry.skill.is_empty() {
        return Err(StatsError::EmptySkill);
    }
    Ok(())
}

fn check_length(bytes: usize) -> Result<(), StatsError> {
    if bytes > MAX_ENTRY_BYTES {
        return Err(StatsError::EntryTooLarge {
            bytes,
            limit: MAX_ENTRY_BYTES,
        });
    }
    Ok(())
}

fn sidecar_path(path: &Path) -> io::Result<PathBuf> {
    let mut name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing skill stats filename"))?
        .to_owned();
    name.push(".lock");
    Ok(path.with_file_name(name))
}

fn private_open_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = &mut options;
    options
}

/// Reads a length-bounded snapshot without taking a lock on the data file.
pub fn read_stats(path: &Path) -> Result<StatsReadReport, io::Error> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(StatsReadReport::default()),
        Err(err) => return Err(err),
    };
    let snapshot_len = file.metadata()?.len();
    let mut reader = BufReader::new((&file).take(snapshot_len));
    let mut report = StatsReadReport::default();
    let mut line = Vec::with_capacity(MAX_ENTRY_BYTES);
    let mut line_len: usize = 0;
    let mut line_no = 1;
    let mut blank = true;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            if !blank && tail_is_stable(path, &file, snapshot_len)? {
                collect_row(&mut report, path, line_no, &line, line_len);
            }
            return Ok(report);
        }

        let newline = chunk.iter().position(|&byte| byte == b'\n');
        let consumed = newline.map_or(chunk.len(), |offset| offset + 1);
        let part = &chunk[..consumed];
        line_len = line_len.saturating_add(consumed);
        blank &= part.iter().all(u8::is_ascii_whitespace);
        if line_len <= MAX_ENTRY_BYTES {
            line.extend_from_slice(part);
        }
        reader.consume(consumed);

        if newline.is_some() {
            if !blank {
                collect_row(&mut report, path, line_no, &line, line_len);
            }
            line.clear();
            line_len = 0;
            line_no += 1;
            blank = true;
        }
    }
}

fn tail_is_stable(path: &Path, data: &File, snapshot_len: u64) -> io::Result<bool> {
    let lock = match File::open(sidecar_path(path)?) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(err) => return Err(err),
    };
    // A writer may be finishing this unterminated row. Completed LF rows are
    // already safe to consume, including any that end at the snapshot boundary.
    match lock.try_lock_shared() {
        Ok(()) => Ok(data.metadata()?.len() == snapshot_len),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

fn collect_row(
    report: &mut StatsReadReport,
    path: &Path,
    line_no: usize,
    line: &[u8],
    line_len: usize,
) {
    let entry = check_length(line_len)
        .map_err(|err| err.to_string())
        .and_then(
            |()| match line.iter().find(|byte| !byte.is_ascii_whitespace()) {
                Some(b'{') => Ok(()),
                _ => Err("expected a skill stats JSON object".into()),
            },
        )
        .and_then(|()| serde_json::from_slice::<StatsEntry>(line).map_err(|err| err.to_string()))
        .and_then(|entry| {
            validate(&entry)
                .map(|()| entry)
                .map_err(|err| err.to_string())
        });
    match entry {
        Ok(entry) => report.entries.push(entry),
        Err(err) => {
            report.corrupt_lines += 1;
            report
                .warnings
                .push(format!("{}:{line_no}: {err}", path.display()));
        }
    }
}

pub fn aggregate_calls(
    entries: &[StatsEntry],
    since_secs: Option<i64>,
    now: i64,
) -> BTreeMap<String, SkillCallAgg> {
    let cutoff = window_cutoff(since_secs, now);
    let mut calls = BTreeMap::new();
    for entry in entries {
        if entry.provider == PROVIDER_DISTILL_AUTO || entry.ts < cutoff {
            continue;
        }
        let agg = calls
            .entry(entry.skill.clone())
            .or_insert_with(|| SkillCallAgg {
                last_used: entry.ts,
                ..SkillCallAgg::default()
            });
        agg.count += 1;
        agg.last_used = agg.last_used.max(entry.ts);
        if !entry.model.is_empty() {
            *agg.models.entry(entry.model.clone()).or_default() += 1;
        }
        if !entry.provider.is_empty() {
            *agg.providers.entry(entry.provider.clone()).or_default() += 1;
        }
    }
    for agg in calls.values_mut() {
        agg.top_model = top_key(&agg.models);
        agg.top_provider = top_key(&agg.providers);
    }
    calls
}

fn top_key(histogram: &BTreeMap<String, u64>) -> String {
    histogram
        .iter()
        .min_by_key(|&(key, count)| (Reverse(count), key))
        .map(|(key, _)| key.clone())
        .unwrap_or_default()
}

pub fn aggregate_funnel(entries: &[StatsEntry], since_secs: Option<i64>, now: i64) -> FunnelAgg {
    let cutoff = window_cutoff(since_secs, now);
    let mut funnel = FunnelAgg::new();
    for entry in entries {
        if entry.provider == PROVIDER_DISTILL_AUTO && entry.ts >= cutoff {
            *funnel
                .entry(entry.stage.clone())
                .or_default()
                .entry(entry.verdict.clone())
                .or_default() += 1;
        }
    }
    funnel
}

fn window_cutoff(seconds: Option<i64>, now: i64) -> i64 {
    seconds
        .filter(|&seconds| seconds > 0)
        .map_or(i64::MIN, |seconds| now.saturating_sub(seconds))
}

pub fn idle_skills(
    set: &SkillSet,
    entries: &[StatsEntry],
    window_secs: i64,
    now: i64,
) -> Vec<IdleSkillRow> {
    let cutoff = window_cutoff(Some(window_secs), now);
    let mut last_calls = BTreeMap::new();
    for entry in entries {
        if entry.provider != PROVIDER_DISTILL_AUTO {
            let last = last_calls.entry(entry.skill.as_str()).or_insert(entry.ts);
            *last = (*last).max(entry.ts);
        }
    }
    let mut rows: Vec<_> = set
        .list()
        .into_iter()
        .filter_map(|skill| {
            let last_used = last_calls.get(skill.name.as_str()).copied();
            if last_used.is_some_and(|ts| ts >= cutoff) {
                return None;
            }
            Some(IdleSkillRow {
                name: skill.name.clone(),
                source: skill.source.clone(),
                last_used,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        a.last_used
            .cmp(&b.last_used)
            .then_with(|| a.name.cmp(&b.name))
    });
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::fs;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "arbitrate-skillstats-{}-{}",
                std::process::id(),
                crate::fs_atomic::opaque_hex_token_32().unwrap()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn stats(&self) -> PathBuf {
            self.0.join("skills").join(".stats.jsonl")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn entry(skill: &str) -> StatsEntry {
        StatsEntry {
            schema_version: 1,
            ts: 1000,
            skill: skill.into(),
            session_id: String::new(),
            project_id: String::new(),
            model: String::new(),
            provider: String::new(),
            stage: String::new(),
            verdict: String::new(),
        }
    }

    #[test]
    fn stats_writer_rejects_unknown_schema_without_writes() {
        let dir = TestDir::new();
        let path = dir.stats();
        let writer = StatsWriter::new(path.clone());
        let result = writer.append(StatsEntry {
            schema_version: 7,
            ..entry("alpha")
        });
        assert!(
            matches!(result, Err(StatsError::InvalidSchemaVersion(7))),
            "{result:?}"
        );
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn stats_rejects_empty_skill_on_write_and_skips_on_read() {
        let dir = TestDir::new();
        let path = dir.stats();
        let writer = StatsWriter::new(path.clone());
        let result = writer.append(entry(""));
        assert!(matches!(result, Err(StatsError::EmptySkill)), "{result:?}");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);

        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            concat!(
                "{\"schema_version\":1,\"ts\":1000,\"skill\":\"alpha\"}\n",
                "{\"schema_version\":1,\"ts\":1000,\"skill\":\"\"}\n",
                "{\"schema_version\":1,\"ts\":1000,\"skill\":\"omega\"}\n",
            ),
        )
        .unwrap();
        let report = read_stats(&path).unwrap();
        assert_eq!(report.entries, [entry("alpha"), entry("omega")]);
        assert_eq!(report.corrupt_lines, 1);
        assert_eq!(report.warnings.len(), 1);
    }

    #[test]
    fn append_creates_private_files_lazily_preserves_order_and_omits_empty_fields() {
        let dir = TestDir::new();
        let path = dir.stats();
        let parent = path.parent().unwrap();
        let lock = parent.join(".stats.jsonl.lock");
        let writer = StatsWriter::new(path.clone());
        assert_eq!(writer.path(), path);
        assert_eq!(read_stats(&path).unwrap(), StatsReadReport::default());
        assert!(!parent.exists());

        writer.append(entry("alpha")).unwrap();
        assert!(lock.is_file());
        fs::write(&lock, b"preserve").unwrap();
        let second = StatsEntry {
            session_id: "session-1".into(),
            project_id: "project-1".into(),
            model: "model-1".into(),
            provider: "provider-1".into(),
            ..entry("beta")
        };
        writer.append(second.clone()).unwrap();
        assert_eq!(fs::read(&lock).unwrap(), b"preserve");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            concat!(
                "{\"schema_version\":1,\"ts\":1000,\"skill\":\"alpha\"}\n",
                "{\"schema_version\":1,\"ts\":1000,\"skill\":\"beta\",",
                "\"session_id\":\"session-1\",\"project_id\":\"project-1\",",
                "\"model\":\"model-1\",\"provider\":\"provider-1\"}\n",
            ),
        );
        assert_eq!(read_stats(&path).unwrap().entries, [entry("alpha"), second]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(parent), 0o700);
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(&lock), 0o600);
        }
    }

    #[test]
    fn line_size_limit_counts_utf8_bytes_and_final_newline() {
        let dir = TestDir::new();
        let path = dir.stats();
        let writer = StatsWriter::new(path.clone());
        // The fixed JSON envelope and its LF take 42 bytes.
        let skill = "é".repeat(1515);
        let exact = entry(&skill);
        let oversized = entry(&(skill + "a"));
        assert!(matches!(
            writer.append(oversized),
            Err(StatsError::EntryTooLarge {
                bytes: 3073,
                limit: 3072
            })
        ));
        assert!(!path.parent().unwrap().exists());
        writer.append(exact.clone()).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 3072);
        assert_eq!(read_stats(&path).unwrap().entries, [exact]);
    }

    #[test]
    fn corrupt_lines_are_counted_once_and_following_rows_survive() {
        let dir = TestDir::new();
        let path = dir.0.join(".stats.jsonl");
        let mut fixture = b"\n \t\r\n\xff\n{\n".to_vec();
        fixture.extend_from_slice(
            concat!(
                "{\"schema_version\":2,\"ts\":1000,\"skill\":\"alpha\"}\n",
                "{\"ts\":1000,\"skill\":\"alpha\"}\n",
                "{\"schema_version\":1,\"ts\":1000}\n",
                "[1,1000,\"array\",\"\",\"\",\"\",\"\",\"\",\"\"]\n",
                "{\"schema_version\":1,\"ts\":1000,\"skill\":\"alpha\"}\r\n",
            )
            .as_bytes(),
        );
        fixture.extend(std::iter::repeat_n(b'x', 72 * 1024));
        fixture.push(b'\n');
        fixture.extend(std::iter::repeat_n(b' ', 72 * 1024));
        fixture.push(b'\n');
        fixture.extend_from_slice(b"{\"schema_version\":1,\"ts\":1000,\"skill\":\"omega\"}\n{");
        fs::write(&path, fixture).unwrap();

        let report = read_stats(&path).unwrap();
        assert_eq!(report.entries, [entry("alpha"), entry("omega")]);
        assert_eq!(report.corrupt_lines, 8);
        assert_eq!(report.warnings.len(), 8);

        // A complete JSON record at EOF is readable even without its LF.
        fs::write(
            &path,
            b"{\"schema_version\":1,\"ts\":1000,\"skill\":\"alpha\"}",
        )
        .unwrap();
        assert_eq!(read_stats(&path).unwrap().entries, [entry("alpha")]);
    }

    #[test]
    fn missing_ts_field_is_treated_as_corrupt_and_following_rows_survive() {
        let dir = TestDir::new();
        let path = dir.0.join(".stats.jsonl");
        fs::write(
            &path,
            concat!(
                "{\"schema_version\":1,\"skill\":\"alpha\"}\n",
                "{\"schema_version\":1,\"ts\":1000,\"skill\":\"omega\"}\n",
            ),
        )
        .unwrap();

        let report = read_stats(&path).unwrap();
        assert_eq!(report.entries, [entry("omega")]);
        assert_eq!(report.corrupt_lines, 1);
        assert_eq!(report.warnings.len(), 1);
        assert!(
            report.warnings[0].starts_with(&format!("{}:1:", path.display())),
            "{:?}",
            report.warnings
        );
    }

    #[test]
    fn readers_keep_complete_rows_at_snapshot_eof_while_writer_holds_sidecar() {
        use std::io::Write;

        let dir = TestDir::new();
        let path = dir.stats();
        StatsWriter::new(path.clone())
            .append(entry("alpha"))
            .unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path.with_file_name(".stats.jsonl.lock"))
            .unwrap();
        lock.lock().unwrap();

        let mut data = fs::OpenOptions::new().append(true).open(&path).unwrap();
        data.write_all(b"{\"schema_version\":1").unwrap();
        let report = read_stats(&path).unwrap();
        assert_eq!(report.entries, [entry("alpha")]);
        assert_eq!(report.corrupt_lines, 0);
        assert!(report.warnings.is_empty());

        data.write_all(b",\"ts\":1000,\"skill\":\"omega\"}\n")
            .unwrap();
        let report = read_stats(&path).unwrap();
        assert_eq!(report.entries, [entry("alpha"), entry("omega")]);
        assert_eq!(report.corrupt_lines, 0);

        data.write_all(b"{").unwrap();
        drop(lock);
        let report = read_stats(&path).unwrap();
        assert_eq!(report.entries, [entry("alpha"), entry("omega")]);
        assert_eq!(report.corrupt_lines, 1);
        assert_eq!(report.warnings.len(), 1);
    }

    #[test]
    fn append_recovers_unterminated_tail_without_losing_new_row() {
        let dir = TestDir::new();
        let path = dir.0.join(".stats.jsonl");
        let writer = StatsWriter::new(path.clone());
        for (tail, expected_entries, expected_corrupt) in [
            (
                &b"{\"schema_version\":1,\"ts\":1000,\"skill\":\"alpha\"}"[..],
                vec![entry("alpha"), entry("omega")],
                0,
            ),
            (&b"{\"schema_version\":1"[..], vec![entry("omega")], 1),
        ] {
            fs::write(&path, tail).unwrap();
            writer.append(entry("omega")).unwrap();
            let report = read_stats(&path).unwrap();
            assert_eq!(report.entries, expected_entries);
            assert_eq!(report.corrupt_lines, expected_corrupt);
            assert_eq!(report.warnings.len(), expected_corrupt);
        }
    }

    #[test]
    fn concurrent_writers_and_readers_keep_whole_rows() {
        const WRITERS: usize = 16;
        const WRITES: usize = 50;
        const READERS: usize = 4;
        let dir = TestDir::new();
        let path = dir.stats();
        let shared = StatsWriter::new(path.clone());
        let start = Barrier::new(WRITERS + READERS);
        let first_writes = Barrier::new(WRITERS + READERS);
        // Keep one writer active until each reader has seen a partial history.
        let first_reads = Barrier::new(READERS + 1);
        let finished = AtomicUsize::new(0);
        let payload = "a".repeat(2500);
        let check = |report: &StatsReadReport| {
            assert_eq!(report.corrupt_lines, 0);
            assert!(report.warnings.is_empty(), "{:?}", report.warnings);
            for entry in &report.entries {
                assert_eq!(entry.session_id, payload);
            }
        };

        thread::scope(|scope| {
            for writer_id in 0..WRITERS {
                let independent = StatsWriter::new(path.clone());
                let shared = &shared;
                let start = &start;
                let first_writes = &first_writes;
                let first_reads = &first_reads;
                let finished = &finished;
                let payload = &payload;
                scope.spawn(move || {
                    let writer = if writer_id % 2 == 0 {
                        shared
                    } else {
                        &independent
                    };
                    let append = |row| {
                        writer.append(StatsEntry {
                            ts: (writer_id * WRITES + row) as i64,
                            session_id: payload.clone(),
                            ..entry("parallel")
                        })
                    };
                    start.wait();
                    let first = append(0);
                    first_writes.wait();
                    if writer_id == 0 {
                        first_reads.wait();
                    }
                    let result = first.and_then(|()| (1..WRITES).try_for_each(append));
                    finished.fetch_add(1, Ordering::Release);
                    result.unwrap();
                });
            }
            for _ in 0..READERS {
                scope.spawn(|| {
                    start.wait();
                    first_writes.wait();
                    let first = read_stats(&path);
                    first_reads.wait();
                    let first = first.unwrap();
                    assert!((WRITERS..WRITERS * WRITES).contains(&first.entries.len()));
                    check(&first);
                    let mut previous = first.entries.len();
                    while finished.load(Ordering::Acquire) < WRITERS {
                        let report = read_stats(&path).unwrap();
                        check(&report);
                        assert!(report.entries.len() >= previous);
                        previous = report.entries.len();
                        thread::yield_now();
                    }
                });
            }
        });

        let final_report = read_stats(&path).unwrap();
        check(&final_report);
        assert_eq!(final_report.entries.len(), WRITERS * WRITES);
        let ids: BTreeSet<_> = final_report.entries.iter().map(|row| row.ts).collect();
        assert_eq!(ids, (0..(WRITERS * WRITES) as i64).collect());
    }

    #[test]
    fn calls_window_uses_latest_timestamp_and_lexical_histogram_ties() {
        let mut rows = vec![
            StatsEntry {
                ts: 900,
                model: "z".into(),
                provider: "a".into(),
                ..entry("alpha")
            },
            StatsEntry {
                ts: 920,
                model: "a".into(),
                provider: "z".into(),
                ..entry("alpha")
            },
            StatsEntry {
                ts: 910,
                ..entry("alpha")
            },
            StatsEntry {
                ts: 899,
                model: "older".into(),
                ..entry("alpha")
            },
            StatsEntry {
                ts: -12,
                ..entry("past")
            },
        ];

        let filtered = aggregate_calls(&rows, Some(100), 1000);
        assert_eq!(
            filtered,
            BTreeMap::from([(
                "alpha".into(),
                SkillCallAgg {
                    count: 3,
                    last_used: 920,
                    top_model: "a".into(),
                    top_provider: "a".into(),
                    models: BTreeMap::from([("a".into(), 1), ("z".into(), 1)]),
                    providers: BTreeMap::from([("a".into(), 1), ("z".into(), 1)]),
                },
            )]),
        );
        rows.reverse();
        assert_eq!(aggregate_calls(&rows, Some(100), 1000), filtered);
        let unfiltered = aggregate_calls(&rows, None, 1000);
        assert_eq!(unfiltered["alpha"].count, 4);
        assert_eq!(unfiltered["past"].last_used, -12);
    }

    #[test]
    fn distillation_rows_round_trip_and_only_count_in_funnel() {
        let dir = TestDir::new();
        let path = dir.stats();
        let writer = StatsWriter::new(path.clone());
        let staged = StatsEntry {
            provider: PROVIDER_DISTILL_AUTO.into(),
            stage: "L4".into(),
            verdict: "DRAFT".into(),
            ..entry("draft")
        };
        let call = StatsEntry {
            stage: "L4".into(),
            verdict: "DRAFT".into(),
            ..entry("alpha")
        };
        let rows = [
            staged.clone(),
            call,
            StatsEntry {
                stage: String::new(),
                verdict: String::new(),
                ..staged.clone()
            },
            StatsEntry {
                ts: 899,
                verdict: "STRENGTHEN".into(),
                ..staged
            },
        ];
        for row in &rows {
            writer.append(row.clone()).unwrap();
        }
        let report = read_stats(&path).unwrap();
        assert_eq!(report.entries, rows);
        assert_eq!(report.corrupt_lines, 0);
        let calls = aggregate_calls(&report.entries, None, 1000);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls["alpha"].count, 1);
        assert_eq!(
            aggregate_funnel(&report.entries, Some(100), 1000),
            BTreeMap::from([
                ("".into(), BTreeMap::from([("".into(), 1)])),
                ("L4".into(), BTreeMap::from([("DRAFT".into(), 1)])),
            ]),
        );
        assert_eq!(
            aggregate_funnel(&report.entries, None, 1000)["L4"]["STRENGTHEN"],
            1
        );
        assert!(aggregate_funnel(&report.entries[1..2], None, 1000).is_empty());
    }

    #[test]
    fn idle_rows_are_set_driven_and_ordered_by_last_call_then_name() {
        let mut set = SkillSet::new();
        for name in [
            "active",
            "old-z",
            "never-z",
            "old-a",
            "never-a",
            "old",
            "only-distilled",
        ] {
            let skill = crate::skill::parse(
                format!("---\nname: {name}\ndescription: fixture\n---\nbody\n").as_bytes(),
                "/fixture/SKILL.md",
            )
            .unwrap();
            assert!(set.add(skill));
        }
        let entries = [
            StatsEntry {
                ts: 900,
                ..entry("active")
            },
            StatsEntry {
                ts: 800,
                ..entry("old-z")
            },
            StatsEntry {
                ts: 800,
                ..entry("old-a")
            },
            StatsEntry {
                ts: 700,
                ..entry("old")
            },
            StatsEntry {
                ts: 600,
                ..entry("old")
            },
            entry("not-loaded"),
            StatsEntry {
                provider: PROVIDER_DISTILL_AUTO.into(),
                ..entry("only-distilled")
            },
        ];
        let rows = idle_skills(&set, &entries, 100, 1000);
        assert_eq!(
            rows.iter()
                .map(|row| (row.name.as_str(), row.last_used))
                .collect::<Vec<_>>(),
            [
                ("never-a", None),
                ("never-z", None),
                ("only-distilled", None),
                ("old", Some(700)),
                ("old-a", Some(800)),
                ("old-z", Some(800)),
            ]
        );
        assert!(rows.iter().all(|row| row.source == "/fixture/SKILL.md"));
        assert!(idle_skills(&SkillSet::new(), &entries, 100, 1000).is_empty());
        assert_eq!(idle_skills(&set, &[], 100, 1000).len(), 7);
    }

    #[test]
    fn aggregate_calls_prefers_higher_count_over_lexical_order() {
        let rows = [
            StatsEntry {
                ts: 1000,
                model: "z".into(),
                provider: "a".into(),
                ..entry("alpha")
            },
            StatsEntry {
                ts: 1001,
                model: "z".into(),
                provider: "z".into(),
                ..entry("alpha")
            },
            StatsEntry {
                ts: 1002,
                model: "a".into(),
                provider: "z".into(),
                ..entry("alpha")
            },
        ];

        let agg = aggregate_calls(&rows, None, 2000);
        assert_eq!(agg["alpha"].count, 3);
        assert_eq!(agg["alpha"].top_model, "z");
        assert_eq!(agg["alpha"].top_provider, "z");
        assert_eq!(
            agg["alpha"].models,
            BTreeMap::from([("a".into(), 1), ("z".into(), 2)])
        );
        assert_eq!(
            agg["alpha"].providers,
            BTreeMap::from([("a".into(), 1), ("z".into(), 2)])
        );
    }

    #[test]
    fn funnel_stage_order_matches_expected_sequence() {
        assert_eq!(
            FUNNEL_STAGE_ORDER,
            ["L0", "L1", "shape", "evidence", "L2", "L3", "L4"]
        );
    }

    #[test]
    fn non_positive_window_disables_cutoff_for_calls_funnel_and_idle() {
        let mut set = SkillSet::new();
        for name in ["ancient", "never", "only-distilled"] {
            let skill = crate::skill::parse(
                format!("---\nname: {name}\ndescription: fixture\n---\nbody\n").as_bytes(),
                "/fixture/SKILL.md",
            )
            .unwrap();
            assert!(set.add(skill));
        }

        let entries = [
            StatsEntry {
                ts: i64::MIN,
                model: "m".into(),
                ..entry("ancient")
            },
            StatsEntry {
                ts: -10,
                provider: PROVIDER_DISTILL_AUTO.into(),
                stage: "L0".into(),
                verdict: "PASS".into(),
                ..entry("only-distilled")
            },
        ];

        // `since_secs <= 0` behaves like `None` (`cutoff = i64::MIN`), keeping all timestamps.
        for window in [None, Some(0), Some(-5)] {
            let calls = aggregate_calls(&entries, window, 1000);
            assert_eq!(calls.len(), 1, "window={window:?}");
            assert_eq!(calls["ancient"].count, 1);
            assert_eq!(calls["ancient"].last_used, i64::MIN);

            let funnel = aggregate_funnel(&entries, window, 1000);
            assert_eq!(
                funnel,
                BTreeMap::from([("L0".into(), BTreeMap::from([("PASS".into(), 1)]))])
            );
        }

        // `window_secs <= 0` uses `cutoff = i64::MIN`, so any recorded call marks the skill active.
        for window_secs in [0, -5] {
            let idle = idle_skills(&set, &entries, window_secs, 1000);
            assert_eq!(
                idle.iter()
                    .map(|row| (row.name.as_str(), row.last_used))
                    .collect::<Vec<_>>(),
                [("never", None), ("only-distilled", None)],
                "window_secs={window_secs}"
            );
        }
    }
}
