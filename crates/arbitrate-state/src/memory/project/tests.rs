use std::cell::{Cell, RefCell};
use std::sync::{Barrier, mpsc};
use std::thread;
use std::time::{Duration, SystemTime};

use super::*;
use crate::fs_atomic::opaque_hex_token_32;

thread_local! {
    pub(super) static FAIL_PUBLISH: Cell<Option<&'static str>> = const { Cell::new(None) };
    pub(super) static BEFORE_WRITE_LOCK: RefCell<Option<mpsc::Sender<()>>> = const { RefCell::new(None) };
}

struct Fixture {
    root: PathBuf,
    paths: Paths,
    cwd: PathBuf,
    dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(opaque_hex_token_32().unwrap());
        let paths = Paths::from_root(root.join("state"));
        let cwd = root.join("cwd");
        fs::create_dir_all(&cwd).unwrap();
        let dir = paths.projects().join(project_id(&cwd)).join("memory");
        Self {
            root,
            paths,
            cwd,
            dir,
        }
    }

    fn open(&self, now: i64) -> Result<ProjectMemory, MemoryError> {
        ProjectMemory::load_or_create(&self.paths, &self.cwd, now)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn file_bytes(dir: &Path, name: &str) -> Option<Vec<u8>> {
    match fs::read(dir.join(name)) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => panic!("reading {name}: {err}"),
    }
}

fn transaction_files(dir: &Path) -> [Option<Vec<u8>>; 5] {
    [INTENT, ACTIVE, HISTORY, ACTIVE_NEXT, HISTORY_NEXT].map(|name| file_bytes(dir, name))
}

#[test]
fn oversized_record_preserves_memory() {
    let fixture = Fixture::new();
    let project = fixture.open(1).unwrap();
    project.add(Entry::new("entry", "", "original"), 2).unwrap();
    project.add(Entry::new("past", "", "past"), 2).unwrap();
    // Existing history is part of the filesystem snapshot.
    project.archive("past", Some("test"), 3).unwrap();
    let before = transaction_files(project.memory_dir());
    let entries = project.entries();

    let baseline = Entry {
        schema_version: 1,
        created_at: 2,
        updated_at: 4,
        last_recalled_at: 2,
        ..Entry::new("entry", "", "")
    };
    let addition = escaped_content_for_line_size(&baseline, MAX_JSONL_LINE_BYTES + 1);
    assert!(matches!(
        project.add(Entry::new("entry", "", addition), 4),
        Err(MemoryError::LineTooLong {
            line: 1,
            limit: MAX_JSONL_LINE_BYTES,
            ..
        })
    ));
    assert_eq!(transaction_files(project.memory_dir()), before);
    assert_eq!(project.entries(), entries);

    let amend_base = Entry {
        last_recalled_at: 4,
        content: "original\n\n---\n1970-01-01T00:00:04Z\n\n".to_owned(),
        ..baseline
    };
    let amendment = escaped_content_for_line_size(&amend_base, MAX_JSONL_LINE_BYTES + 1);
    assert!(matches!(
        project.amend("entry", &amendment, 4),
        Err(MemoryError::LineTooLong {
            line: 1,
            limit: MAX_JSONL_LINE_BYTES,
            ..
        })
    ));
    assert_eq!(transaction_files(project.memory_dir()), before);
    assert_eq!(project.entries(), entries);
}

fn escaped_content_for_line_size(baseline: &Entry, bytes: usize) -> String {
    let extra = bytes - serde_json::to_vec(baseline).unwrap().len();
    // A quote costs two serialized bytes. An ordinary letter costs one.
    let mut content = "\"".repeat(extra / 2);
    if !extra.is_multiple_of(2) {
        content.push('x');
    }
    content
}

#[test]
fn archive_metadata_is_included_in_the_row_limit() {
    let fixture = Fixture::new();
    let project = fixture.open(1).unwrap();
    let mut entry = Entry {
        created_at: 2,
        updated_at: 2,
        last_recalled_at: 2,
        ..Entry::new("entry", "", "")
    };
    entry.content = escaped_content_for_line_size(&entry, MAX_JSONL_LINE_BYTES);
    let expected = project.add(entry, 2).unwrap();
    assert_eq!(
        file_bytes(&fixture.dir, ACTIVE).unwrap().len(),
        MAX_JSONL_LINE_BYTES + 1
    );
    let before = transaction_files(&fixture.dir);

    assert!(matches!(project.archive("entry", None, 3),
        Err(MemoryError::LineTooLong { ref path, line: 1, .. }) if path == &fixture.dir.join(HISTORY)));
    assert_eq!(transaction_files(&fixture.dir), before);
    assert_eq!(project.entries(), vec![expected]);
}

#[test]
fn archive_retries_once_after_active_publish_failure() {
    for failed_side in [ACTIVE, HISTORY] {
        let fixture = Fixture::new();
        let project = fixture.open(1).unwrap();
        let entry = project.add(Entry::new("entry", "", "original"), 2).unwrap();

        FAIL_PUBLISH.set(Some(failed_side));
        let failed = project.archive("entry", Some("test"), 3);
        FAIL_PUBLISH.set(None);
        assert!(
            matches!(failed, Err(MemoryError::Io { ref path, .. }) if path == &fixture.dir.join(failed_side))
        );

        let before = transaction_files(&fixture.dir);
        let written: serde_json::Value =
            serde_json::from_slice(before[0].as_ref().unwrap()).unwrap();
        assert!(
            written
                .get("history_old_sha")
                .is_some_and(serde_json::Value::is_null)
        );
        assert!(
            written
                .get("active_old_sha")
                .is_some_and(serde_json::Value::is_string)
        );
        assert_eq!(before[2].is_some(), failed_side == ACTIVE);
        assert!(before[3].is_some());
        assert_eq!(before[4].is_some(), failed_side == HISTORY);
        assert_eq!(project.entries(), vec![entry]);

        assert!(matches!(
            ProjectMemory::load_read_only(&fixture.paths, &fixture.cwd),
            Err(MemoryError::RecoveryRequired { .. })
        ));
        assert_eq!(transaction_files(&fixture.dir), before);
        let recovered = fixture.open(4).unwrap();
        assert!(recovered.entries().is_empty());
        assert!(
            matches!(recovered.archive("entry", None, 4), Err(MemoryError::NotFound(ref name)) if name == "entry")
        );
        assert_eq!(fixture.open(5).unwrap().load_archived().unwrap().len(), 1);
        let complete = transaction_files(&fixture.dir);
        assert!(complete[0].is_none() && complete[3].is_none() && complete[4].is_none());
    }
}

const ROW: &[u8] = b"{\"schema_version\":1,\"name\":\"entry\",\"tagline\":\"\",\"content\":\"original\",\"created_at\":2,\"updated_at\":2}\n";
const ARCHIVE_ROW: &[u8] = b"{\"schema_version\":1,\"name\":\"entry\",\"tagline\":\"\",\"content\":\"original\",\"created_at\":2,\"updated_at\":2,\"archived_at\":3,\"archive_reason\":\"test\"}\n";
const THIRD_ACTIVE_ROW: &[u8] = b"{\"schema_version\":1,\"name\":\"entry\",\"tagline\":\"\",\"content\":\"third state\",\"created_at\":2,\"updated_at\":2}\n";
const HISTORY_OLD: &[u8] = b"";

fn intent_json(active_old: Option<&[u8]>, history_old: Option<&[u8]>) -> String {
    use crate::fs_atomic::sha256_hex;
    let active_old = serde_json::to_string(&active_old.map(sha256_hex)).unwrap();
    let history_old = serde_json::to_string(&history_old.map(sha256_hex)).unwrap();
    format!(
        r#"{{"schema_version":1,"active_old_sha":{active_old},"active_new_sha":"{}","history_old_sha":{history_old},"history_new_sha":"{}"}}"#,
        sha256_hex(b""),
        sha256_hex(ARCHIVE_ROW),
    )
}

fn install_intent(
    fixture: &Fixture,
    raw: &str,
    active_old: Option<&[u8]>,
    history_old: Option<&[u8]>,
) {
    fs::create_dir_all(&fixture.dir).unwrap();
    fs::write(fixture.dir.join(INTENT), raw).unwrap();
    fs::write(fixture.dir.join(ACTIVE_NEXT), b"").unwrap();
    fs::write(fixture.dir.join(HISTORY_NEXT), ARCHIVE_ROW).unwrap();
    for (name, old) in [(ACTIVE, active_old), (HISTORY, history_old)] {
        if let Some(old) = old {
            fs::write(fixture.dir.join(name), old).unwrap();
        }
    }
}

fn assert_recovery_rejected(fixture: &Fixture, case: &str) {
    let before = transaction_files(&fixture.dir);
    assert!(
        matches!(
            fixture.open(4),
            Err(MemoryError::RecoveryRequired { ref path }) if path == &fixture.dir.join(INTENT)
        ),
        "{case}"
    );
    assert_eq!(transaction_files(&fixture.dir), before, "{case}");
}

#[test]
fn archive_preflights_both_sides_before_publishing_history() {
    for (file, bad_contents) in [(ACTIVE, THIRD_ACTIVE_ROW), (ACTIVE_NEXT, ROW)] {
        let fixture = Fixture::new();
        install_intent(&fixture, &intent_json(Some(ROW), None), Some(ROW), None);
        fs::write(fixture.dir.join(file), bad_contents).unwrap();
        assert_recovery_rejected(&fixture, file);
    }
}

#[test]
fn archive_intent_requires_both_nullable_keys_and_accepts_null_for_missing_old_file() {
    for (field, active, history) in [
        ("active_old_sha", None, Some(HISTORY_OLD)),
        ("history_old_sha", Some(ROW), None),
    ] {
        let fixture = Fixture::new();
        let valid = intent_json(active, history);
        let invalid = valid.replace(&format!("\"{field}\":null,"), "");
        assert_ne!(invalid, valid);
        install_intent(&fixture, &invalid, active, history);
        assert_recovery_rejected(&fixture, field);

        fs::write(fixture.dir.join(INTENT), valid).unwrap();
        let recovered = fixture.open(4).unwrap();
        assert!(recovered.entries().is_empty());
        assert_eq!(recovered.load_archived().unwrap().len(), 1);
        assert!(!fixture.dir.join(INTENT).exists());
    }
}

#[test]
fn archive_intent_rejects_invalid_raw_json_and_digests() {
    let valid = intent_json(Some(ROW), None);
    for (case, raw) in [
        (
            "duplicate old",
            valid.replace(
                "\"history_old_sha\":null,",
                "\"history_old_sha\":null,\"history_old_sha\":null,",
            ),
        ),
        (
            "duplicate version",
            valid.replace(
                "\"schema_version\":1,",
                "\"schema_version\":1,\"schema_version\":1,",
            ),
        ),
        (
            "unknown field",
            valid.replace(
                "\"schema_version\":1,",
                "\"schema_version\":1,\"extra\":null,",
            ),
        ),
        (
            "missing version",
            valid.replace("\"schema_version\":1,", ""),
        ),
        (
            "unknown version",
            valid.replace("\"schema_version\":1,", "\"schema_version\":2,"),
        ),
        (
            "wrong version type",
            valid.replace("\"schema_version\":1,", "\"schema_version\":\"1\","),
        ),
        (
            "null new digest",
            valid.replace(
                &format!("\"{}\"", crate::fs_atomic::sha256_hex(b"")),
                "null",
            ),
        ),
        (
            "wrong old digest type",
            valid.replace("\"history_old_sha\":null,", "\"history_old_sha\":1,"),
        ),
        (
            "non-hex old digest",
            valid.replace(
                "\"history_old_sha\":null,",
                &format!("\"history_old_sha\":\"{}\",", "G".repeat(64)),
            ),
        ),
        (
            "uppercase new digest",
            valid.replace(
                &crate::fs_atomic::sha256_hex(b""),
                &crate::fs_atomic::sha256_hex(b"").to_ascii_uppercase(),
            ),
        ),
        ("trailing input", format!("{valid} true")),
        (
            "positional array",
            format!(
                r#"[1,"{}","{}",null,"{}"]"#,
                crate::fs_atomic::sha256_hex(ROW),
                crate::fs_atomic::sha256_hex(b""),
                crate::fs_atomic::sha256_hex(ARCHIVE_ROW)
            ),
        ),
        (
            "missing new digest",
            valid.replace(
                &format!(
                    r#","history_new_sha":"{}""#,
                    crate::fs_atomic::sha256_hex(ARCHIVE_ROW)
                ),
                "",
            ),
        ),
    ] {
        let fixture = Fixture::new();
        install_intent(&fixture, &raw, Some(ROW), None);
        assert_recovery_rejected(&fixture, case);
    }
}

#[test]
fn crud_keeps_insertion_order_and_filters_stale_index_entries() {
    let fixture = Fixture::new();
    let project = fixture.open(10).unwrap();
    let initial = project
        .add(Entry::new("zeta", "Z", "original"), 11)
        .unwrap();
    assert_eq!(
        (
            initial.created_at,
            initial.updated_at,
            initial.last_recalled_at
        ),
        (11, 11, 11)
    );
    project.add(Entry::new("alpha", "A", ""), 12).unwrap();
    let stale = Entry {
        stale_since: Some(12),
        ..Entry::new("hidden", "stale", "direct lookup still works")
    };
    project.add(stale, 12).unwrap();

    let replacement = Entry {
        schema_version: 99,
        ..Entry::new("zeta", "replacement", "original")
    };
    let entry = project.add(replacement, 20).unwrap();
    assert_eq!(entry.schema_version, 1);
    assert_eq!(
        (entry.created_at, entry.updated_at, entry.last_recalled_at),
        (11, 20, 11)
    );
    assert_eq!(
        project.index(),
        vec![
            IndexEntry {
                name: "alpha".to_owned(),
                tagline: "A".to_owned()
            },
            IndexEntry {
                name: "zeta".to_owned(),
                tagline: "replacement".to_owned()
            },
        ],
    );
    assert!(project.get("hidden").unwrap().is_stale());
    assert_eq!(
        project
            .entries()
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["zeta", "alpha", "hidden"]
    );

    let amended = project.amend("zeta", "added", 86_400).unwrap();
    assert_eq!(
        amended.content,
        "original\n\n---\n1970-01-02T00:00:00Z\n\nadded"
    );
    assert_eq!(
        (
            amended.updated_at,
            amended.last_recalled_at,
            amended.recall_count
        ),
        (86_400, 86_400, 0)
    );
    assert_eq!(
        project.touch_recall("zeta", 86_401).unwrap().recall_count,
        1
    );
    assert!(matches!(
        project.add(Entry::new("", "", ""), 86_402),
        Err(MemoryError::EmptyName)
    ));
    assert!(matches!(
        project.touch_recall("missing", 86_402),
        Err(MemoryError::NotFound(_))
    ));
    assert!(matches!(
        project.amend("missing", "", 86_402),
        Err(MemoryError::NotFound(_))
    ));
    assert!(project.remove("hidden").unwrap());
    assert!(!project.remove("hidden").unwrap());
    let archived = project.archive("alpha", Some(" "), 86_402).unwrap();
    assert_eq!(archived.archived_at, Some(86_402));
    assert!(
        archived
            .archive_reason
            .as_deref()
            .is_some_and(|reason| !reason.is_empty())
    );

    let reopened = fixture.open(90_000).unwrap();
    assert_eq!(reopened.entries(), project.entries());
    assert_eq!(reopened.load_archived().unwrap(), vec![archived]);
    assert_eq!(reopened.get("zeta").unwrap().last_recalled_at, 86_401);
}

#[test]
fn auto_sourced_entries_promote_on_third_observation_or_recall() {
    let fixture = Fixture::new();
    let project = fixture.open(10).unwrap();
    for count in 1..=3 {
        let entry = Entry {
            auto_sourced: true,
            observe_count: 1,
            ..Entry::new("observed", "", "")
        };
        let entry = project.add(entry, 10 + count).unwrap();
        assert_eq!(entry.observe_count, count as u64);
        assert_eq!(entry.auto_sourced, count < 3);
    }
    let entry = Entry {
        auto_sourced: true,
        ..Entry::new("recalled", "", "")
    };
    project.add(entry, 20).unwrap();
    for count in 1..=3 {
        let entry = project.touch_recall("recalled", 20 + count).unwrap();
        assert_eq!(entry.recall_count, count as u64);
        assert_eq!(entry.auto_sourced, count < 3);
    }
    let reopened = fixture.open(25).unwrap();
    assert!(!reopened.get("recalled").unwrap().auto_sourced);
    assert!(!reopened.get("observed").unwrap().auto_sourced);
}

#[test]
fn gc_respects_grace_periods_and_archives_only_after_continuous_staleness() {
    const DAY: i64 = 86_400;
    let fixture = Fixture::new();
    let project = fixture.open(DAY).unwrap();
    let now = 100 * DAY;
    for (name, created_at, pinned, auto_sourced) in [
        ("pinned", DAY, true, false),
        ("fresh", now - 6 * DAY, false, false),
        ("automatic", now - 29 * DAY, false, true),
        ("cold", DAY, false, false),
        ("recalled", DAY, false, false),
    ] {
        let entry = Entry {
            created_at,
            pinned,
            auto_sourced,
            ..Entry::new(name, "", "")
        };
        project.add(entry, created_at).unwrap();
    }

    let first = project.run_gc_with_half_life(now, 0).unwrap();
    assert_eq!(first.half_life_secs, 30 * DAY);
    assert_eq!(
        (
            first.examined,
            first.skipped,
            first.marked_stale,
            first.archived
        ),
        (5, 3, 2, 0)
    );
    assert_eq!(project.get("cold").unwrap().stale_since, Some(now));
    assert_eq!(
        project
            .touch_recall("recalled", now + DAY)
            .unwrap()
            .stale_since,
        Some(now)
    );
    let next = project.run_gc_with_half_life(now + DAY, -1).unwrap();
    assert_eq!((next.marked_stale, next.unmarked_stale), (1, 1));
    assert_eq!(next.half_life_secs, 30 * DAY);

    assert_eq!(
        project
            .run_gc_with_half_life(now + 60 * DAY - 1, 30 * DAY)
            .unwrap()
            .archived,
        0
    );
    assert_eq!(
        project
            .run_gc_with_half_life(now + 60 * DAY, 30 * DAY)
            .unwrap()
            .archived,
        1
    );
    assert!(project.get("cold").is_none());
    assert!(project.get("recalled").is_some());
    assert!(project.get("pinned").is_some());
    let archived = fixture
        .open(now + 60 * DAY)
        .unwrap()
        .load_archived()
        .unwrap();
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].name, "cold");
    assert_eq!(archived[0].archived_at, Some(now + 60 * DAY));
    assert_eq!(archived[0].archive_reason.as_deref(), Some("decay-gc"));
}

#[test]
fn gc_without_changes_preserves_active_file() {
    let fixture = Fixture::new();
    let project = fixture.open(10).unwrap();
    let now = 7 * 86_400 + 10;
    let entry = Entry {
        created_at: 10,
        ..Entry::new("active", "", "")
    };
    project.add(entry, now).unwrap();
    let path = fixture.dir.join(ACTIVE);
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1234);
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let old = fs::metadata(&path).unwrap().modified().unwrap();
    let report = project.run_gc_with_half_life(now, 1).unwrap();
    assert_eq!((report.examined, report.skipped), (1, 0));
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), old);
}

#[test]
fn projects_follow_exact_markers_when_moved() {
    let fixture = Fixture::new();
    let fallback = project_id(&fixture.cwd);
    let marker = marker_path(&fixture.cwd);
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::write(&marker, b"0123456789ABCDEF\n").unwrap();
    assert_eq!(resolve_memory_project_id(&fixture.cwd), fallback);
    for invalid in [
        b"0123456789abcdef".as_slice(),
        b"0123456789abcdef\r\n",
        b"0123456789abcdef\n\n",
        b" 123456789abcdef\n",
    ] {
        assert!(parse_project_id_marker(invalid).is_none());
    }

    let original = fixture.open(10).unwrap();
    original.add(Entry::new("retained", "", ""), 11).unwrap();
    assert_eq!(original.id(), fallback);
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        format!("{fallback}\n")
    );
    let moved = fixture.root.join("moved");
    fs::rename(&fixture.cwd, &moved).unwrap();
    assert_ne!(project_id(&moved), fallback);

    let moved = ProjectMemory::load_or_create(&fixture.paths, &moved, 20).unwrap();
    assert_eq!(moved.id(), fallback);
    assert_eq!(
        moved.abs_path(),
        fixture.root.join("moved").to_string_lossy()
    );
    assert_eq!(
        (moved.manifest().created_at, moved.manifest().updated_at),
        (10, 20)
    );
    assert!(moved.get("retained").is_some());
}

#[test]
fn opens_when_the_project_cannot_store_its_marker() {
    let fixture = Fixture::new();
    // A regular file at this position makes marker publication fail on every platform.
    let blocked = fixture.cwd.join(ROOT_DIR_NAME);
    fs::write(&blocked, b"existing project file").unwrap();
    let project = fixture.open(10).unwrap();
    assert_eq!(project.id(), project_id(&fixture.cwd));
    assert_eq!(fs::read(blocked).unwrap(), b"existing project file");
    assert!(!marker_path(&fixture.cwd).exists());
}

#[test]
fn read_only_project_never_creates_or_updates_state() {
    let fixture = Fixture::new();
    assert!(
        ProjectMemory::load_read_only(&fixture.paths, &fixture.cwd)
            .unwrap()
            .is_none()
    );
    assert!(!fixture.paths.root().exists());
    assert!(!marker_path(&fixture.cwd).exists());

    let project = fixture.open(10).unwrap();
    project.add(Entry::new("entry", "", "value"), 11).unwrap();
    let marker = marker_path(&fixture.cwd);
    fs::remove_file(&marker).unwrap();
    let active = file_bytes(&fixture.dir, ACTIVE);
    let manifest = file_bytes(&fixture.dir, MANIFEST);

    for remove_lock in [false, true] {
        if remove_lock {
            fs::remove_file(fixture.dir.join(WRITE_LOCK)).unwrap();
        }
        let snapshot = ProjectMemory::load_read_only(&fixture.paths, &fixture.cwd)
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.get("entry").unwrap().content, "value");
        assert!(snapshot.load_archived().unwrap().is_empty());
        assert_eq!(
            ProjectMemory::list_projects(&fixture.paths).unwrap().len(),
            1
        );
        assert!(!marker.exists());
        assert_eq!(fixture.dir.join(WRITE_LOCK).exists(), !remove_lock);
        assert_eq!(file_bytes(&fixture.dir, ACTIVE), active);
        assert_eq!(file_bytes(&fixture.dir, MANIFEST), manifest);
    }
}

#[test]
fn list_projects_ignores_unrelated_directories_and_reports_corrupt_manifests() {
    let fixture = Fixture::new();
    let project_root = fixture.paths.projects();
    assert!(
        ProjectMemory::list_projects(&fixture.paths)
            .unwrap()
            .is_empty()
    );
    fs::create_dir_all(project_root.join("0000000000000000").join("assets")).unwrap();
    fs::create_dir_all(project_root.join("bad-id").join("memory")).unwrap();
    fs::write(project_root.join("ffffffffffffffff"), "not a directory").unwrap();
    let ids = ["bbbbbbbbbbbbbbbb", "1111111111111111"];
    for id in ids {
        let cwd = fixture.root.join(id);
        let marker = marker_path(&cwd);
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        fs::write(marker, format!("{id}\n")).unwrap();
        ProjectMemory::load_or_create(&fixture.paths, &cwd, 10).unwrap();
    }
    let projects = ProjectMemory::list_projects(&fixture.paths).unwrap();
    assert_eq!(
        projects.iter().map(ProjectMemory::id).collect::<Vec<_>>(),
        [ids[1], ids[0]]
    );

    let path = project_root.join(ids[0]).join("memory").join(MANIFEST);
    fs::write(&path, br#"{"schema_version":2}"#).unwrap();
    assert!(matches!(ProjectMemory::list_projects(&fixture.paths),
        Err(MemoryError::InvalidSchemaVersion { path: found, line: None, found: 2 }) if found == path));
    fs::write(&path, b"invalid JSON").unwrap();
    assert!(matches!(ProjectMemory::list_projects(&fixture.paths),
        Err(MemoryError::CorruptJson { path: found, line: None, .. }) if found == path));
}

#[test]
fn readonly_requires_recovery_when_only_intent_exists() {
    let fixture = Fixture::new();
    fs::create_dir_all(&fixture.dir).unwrap();
    fs::write(fixture.dir.join(INTENT), b"unfinished write").unwrap();
    let before = transaction_files(&fixture.dir);

    assert!(matches!(
        ProjectMemory::load_read_only(&fixture.paths, &fixture.cwd),
        Err(MemoryError::RecoveryRequired { .. })
    ));
    assert!(matches!(
        ProjectMemory::list_projects(&fixture.paths),
        Err(MemoryError::RecoveryRequired { .. })
    ));
    assert!(!fixture.dir.join(WRITE_LOCK).exists());
    assert!(!fixture.dir.join(MANIFEST).exists());
    assert_eq!(transaction_files(&fixture.dir), before);
}

#[test]
fn readonly_resamples_when_first_writer_creates_lock_during_a_failed_sample() {
    let fixture = Fixture::new();
    fs::create_dir_all(&fixture.dir).unwrap();
    let path = fixture.dir.join(ACTIVE);
    fs::write(&path, b"bad sample").unwrap();
    let mut samples = 0;

    let result = with_read_lock(&fixture.dir, || {
        samples += 1;
        let rows = read_entries(&path);
        if samples == 1 {
            // This writer completes before the reader checks the stable lock again.
            let _writer = lock_for_write(&fixture.dir).unwrap();
            fs::write(&path, ROW).unwrap();
            assert!(matches!(rows, Err(MemoryError::CorruptJson { .. })));
        }
        rows
    })
    .unwrap();
    assert_eq!(samples, 2);
    assert_eq!(result[0].name, "entry");
}

#[test]
fn readonly_open_accepts_existing_lock_without_write_access() {
    let fixture = Fixture::new();
    let project = fixture.open(1).unwrap();
    project.add(Entry::new("entry", "", ""), 2).unwrap();
    project.archive("entry", Some("test"), 3).unwrap();
    let lock_path = fixture.dir.join(WRITE_LOCK);
    let original_mode = fs::metadata(&lock_path).unwrap().permissions();
    let mut read_only = original_mode.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&lock_path, read_only).unwrap();
    let loaded = ProjectMemory::load_read_only(&fixture.paths, &fixture.cwd);
    let archived = project.load_archived();
    let listed = ProjectMemory::list_projects(&fixture.paths);
    fs::set_permissions(&lock_path, original_mode).unwrap();

    assert!(loaded.unwrap().unwrap().entries().is_empty());
    assert_eq!(archived.unwrap().len(), 1);
    assert_eq!(listed.unwrap().len(), 1);
}

#[test]
fn concurrent_first_writers_preserve_one_creation_time() {
    fn assert_shared<T: Send + Sync>() {}
    assert_shared::<ProjectMemory>();

    let fixture = Fixture::new();
    let start = Barrier::new(2);
    let (first, second) = thread::scope(|scope| {
        let a = scope.spawn(|| {
            start.wait();
            fixture.open(10).unwrap().manifest()
        });
        let b = scope.spawn(|| {
            start.wait();
            fixture.open(20).unwrap().manifest()
        });
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(first.created_at, second.created_at);
    assert!([10, 20].contains(&first.created_at));
    assert_eq!(
        fixture.open(30).unwrap().manifest().created_at,
        first.created_at
    );
}

#[test]
fn stale_handle_save_and_mutation_keep_latest_disk_baseline() {
    let fixture = Fixture::new();
    let stale = fixture.open(1).unwrap();
    stale.add(Entry::new("old", "", ""), 2).unwrap();
    let other = fixture.open(3).unwrap();
    other.add(Entry::new("new", "", ""), 4).unwrap();
    other.archive("old", Some("archived elsewhere"), 5).unwrap();
    stale.save().unwrap();
    assert!(stale.get("old").is_none());
    assert!(stale.get("new").is_some());
    assert_eq!(stale.manifest().updated_at, 3);

    other.add(Entry::new("other", "", ""), 6).unwrap();
    stale.touch_recall("new", 7).unwrap();
    assert!(stale.get("other").is_some());
    assert_eq!(stale.load_archived().unwrap().len(), 1);
    assert_eq!(fixture.open(8).unwrap().entries(), stale.entries());
}

#[test]
fn waiting_for_os_lock_does_not_hold_the_inner_state_lock() {
    let fixture = Fixture::new();
    let project = fixture.open(1).unwrap();
    let held = lock_for_write(&fixture.dir).unwrap();
    let (notify, wait) = mpsc::channel();
    thread::scope(|scope| {
        let worker = scope.spawn(|| {
            BEFORE_WRITE_LOCK.set(Some(notify));
            project.add(Entry::new("entry", "", ""), 2)
        });
        let at_lock = wait.recv_timeout(Duration::from_secs(5));
        let readable = project.state.try_read().is_ok();
        drop(held);
        assert!(
            at_lock.is_ok(),
            "worker did not reach its file-lock acquisition"
        );
        assert!(readable, "file-lock waiter held the in-memory lock");
        worker.join().unwrap().unwrap();
    });
    assert!(project.get("entry").is_some());
}

#[test]
fn entry_decode_rejects_invalid_rows_and_uses_missing_optional_defaults() {
    let fixture = Fixture::new();
    fixture.open(1).unwrap();
    let path = fixture.dir.join(ACTIVE);
    fs::write(&path, ROW).unwrap();
    let defaults = fixture.open(2).unwrap().get("entry").unwrap();
    assert_eq!(defaults.last_recalled_at, 0);
    assert_eq!(defaults.recall_count, 0);
    assert!(defaults.tags.is_empty());
    assert!(!defaults.pinned);
    let cases = [
        ("missing", r#"{"name":"x"}"#),
        ("version", r#"{"schema_version":2}"#),
        ("structure", r#"{"schema_version":1,"name":"x"}"#),
        (
            "empty",
            r#"{"schema_version":1,"name":"","tagline":"","content":"","created_at":1,"updated_at":1}"#,
        ),
        ("blank", "\n"),
    ];
    for (case, bad) in cases {
        let data = [ROW, bad.as_bytes()].concat();
        fs::write(&path, &data).unwrap();
        let error = fixture.open(3).unwrap_err();
        match case {
            "missing" => assert!(matches!(
                error,
                MemoryError::MissingSchemaVersion { line: Some(2), .. }
            )),
            "version" => assert!(matches!(
                error,
                MemoryError::InvalidSchemaVersion {
                    line: Some(2),
                    found: 2,
                    ..
                }
            )),
            "empty" => assert!(matches!(error, MemoryError::EmptyEntryName { line: 2, .. })),
            _ => assert!(matches!(
                error,
                MemoryError::CorruptJson { line: Some(2), .. }
            )),
        }
        assert_eq!(fs::read(&path).unwrap(), data);
    }
}

#[test]
fn observe_stats_are_optional_versioned_and_persistent() {
    let fixture = Fixture::new();
    let project = fixture.open(1).unwrap();
    assert!(project.load_observe_stats().unwrap().is_none());
    let stats = ObserveStats {
        schema_version: 1,
        sessions_observed: 5,
        candidates_seen: 8,
        candidates_saved: 3,
        updated_at: 2,
    };
    project.save_observe_stats(&stats).unwrap();
    assert_eq!(
        fixture.open(3).unwrap().load_observe_stats().unwrap(),
        Some(stats)
    );
    fs::write(
        fixture.dir.join(STATS),
        br#"{"schema_version":1,"updated_at":4}"#,
    )
    .unwrap();
    let counts = project.load_observe_stats().unwrap().unwrap();
    assert_eq!(
        (
            counts.sessions_observed,
            counts.candidates_seen,
            counts.candidates_saved
        ),
        (0, 0, 0)
    );
    fs::write(fixture.dir.join(STATS), br#"{"updated_at":4}"#).unwrap();
    assert!(matches!(
        project.load_observe_stats(),
        Err(MemoryError::MissingSchemaVersion { .. })
    ));
}

#[test]
fn archive_preflight_does_not_publish_if_active_target_is_a_directory() {
    let fixture = Fixture::new();
    install_intent(&fixture, &intent_json(None, None), None, None);
    let active = fixture.dir.join(ACTIVE);
    fs::create_dir(&active).unwrap();
    let history_next = file_bytes(&fixture.dir, HISTORY_NEXT);
    let active_next = file_bytes(&fixture.dir, ACTIVE_NEXT);
    let intent = file_bytes(&fixture.dir, INTENT);

    assert!(matches!(
        fixture.open(4),
        Err(MemoryError::RecoveryRequired { .. })
    ));
    assert!(active.is_dir());
    assert!(!fixture.dir.join(HISTORY).exists());
    assert_eq!(file_bytes(&fixture.dir, HISTORY_NEXT), history_next);
    assert_eq!(file_bytes(&fixture.dir, ACTIVE_NEXT), active_next);
    assert_eq!(file_bytes(&fixture.dir, INTENT), intent);
}

#[test]
fn is_valid_project_id_checks_length_case_and_hex_digits() {
    assert!(is_valid_project_id("0123456789abcdef"));
    assert!(is_valid_project_id("aaaaaaaaaaaaaaaa"));
    for invalid in [
        "",
        "0123456789abcde",
        "0123456789abcdef0",
        "0123456789ABCDEF",
        "0123456789abcdeg",
        " 123456789abcdef",
        "0123456789abcde ",
        "0123456 89abcdef",
    ] {
        assert!(
            !is_valid_project_id(invalid),
            "expected invalid: {invalid:?}"
        );
    }
}

#[test]
fn gc_does_not_archive_stale_but_shallow() {
    const DAY: i64 = 86_400;
    let fixture = Fixture::new();
    let project = fixture.open(0).unwrap();
    let entry = Entry {
        created_at: 0,
        ..Entry::new("shallow", "", "stays above archive threshold")
    };
    project.add(entry, 0).unwrap();

    let half_life = 120 * DAY;
    let first_gc = 90 * DAY;
    let marked = project.run_gc_with_half_life(first_gc, half_life).unwrap();
    assert_eq!((marked.marked_stale, marked.archived), (1, 0));

    let still_shallow = project
        .run_gc_with_half_life(first_gc + 60 * DAY, half_life)
        .unwrap();
    assert_eq!(
        (
            still_shallow.marked_stale,
            still_shallow.unmarked_stale,
            still_shallow.archived
        ),
        (0, 0, 0)
    );
    let current = project.get("shallow").unwrap();
    assert_eq!(current.stale_since, Some(first_gc));
    let s = score(&current, first_gc + 60 * DAY, half_life);
    assert!((ARCHIVE_THRESHOLD..STALENESS_THRESHOLD).contains(&s));
}

#[test]
fn gc_recovery_resets_archive_clock() {
    const DAY: i64 = 86_400;
    let fixture = Fixture::new();
    let project = fixture.open(0).unwrap();
    let half_life = 30 * DAY;
    project
        .add(
            Entry {
                created_at: 0,
                ..Entry::new("recovered", "", "recovers on recall")
            },
            0,
        )
        .unwrap();

    let t1 = 30 * DAY;
    assert_eq!(
        project
            .run_gc_with_half_life(t1, half_life)
            .unwrap()
            .marked_stale,
        1
    );
    assert_eq!(project.get("recovered").unwrap().stale_since, Some(t1));

    let t2 = 40 * DAY;
    project.touch_recall("recovered", t2).unwrap();
    let unmarked = project.run_gc_with_half_life(t2, half_life).unwrap();
    assert_eq!((unmarked.unmarked_stale, unmarked.archived), (1, 0));
    assert_eq!(project.get("recovered").unwrap().stale_since, None);

    let t3 = 90 * DAY;
    let re_marked = project.run_gc_with_half_life(t3, half_life).unwrap();
    assert_eq!((re_marked.marked_stale, re_marked.archived), (1, 0));
    assert_eq!(project.get("recovered").unwrap().stale_since, Some(t3));

    assert_eq!(
        project
            .run_gc_with_half_life(t3 + 60 * DAY - 1, half_life)
            .unwrap()
            .archived,
        0
    );
    assert_eq!(
        project
            .run_gc_with_half_life(t3 + 60 * DAY, half_life)
            .unwrap()
            .archived,
        1
    );
    assert!(project.get("recovered").is_none());
}

#[test]
fn gc_marks_auto_sourced_stale_after_30_day_grace() {
    const DAY: i64 = 86_400;
    let fixture = Fixture::new();
    let project = fixture.open(0).unwrap();
    project
        .add(
            Entry {
                created_at: 0,
                auto_sourced: true,
                ..Entry::new("auto-entry", "", "observed")
            },
            0,
        )
        .unwrap();

    let half_life = 10 * DAY;
    let before_grace = project
        .run_gc_with_half_life(30 * DAY - 1, half_life)
        .unwrap();
    assert_eq!((before_grace.skipped, before_grace.marked_stale), (1, 0));
    assert_eq!(project.get("auto-entry").unwrap().stale_since, None);

    let at_grace = project.run_gc_with_half_life(30 * DAY, half_life).unwrap();
    assert_eq!((at_grace.skipped, at_grace.marked_stale), (0, 1));
    assert_eq!(
        project.get("auto-entry").unwrap().stale_since,
        Some(30 * DAY)
    );
}

#[test]
fn fresh_entry_omits_optional_empty_fields_in_jsonl() {
    let fixture = Fixture::new();
    let project = fixture.open(10).unwrap();
    project
        .add(Entry::new("fresh", "tag", "content"), 10)
        .unwrap();
    let raw = fs::read_to_string(fixture.dir.join(ACTIVE)).unwrap();
    let obj: serde_json::Map<String, serde_json::Value> = serde_json::from_str(raw.trim()).unwrap();
    for omitted in ["stale_since", "archived_at", "archive_reason", "tags"] {
        assert!(
            !obj.contains_key(omitted),
            "unexpected key {omitted} in {raw}"
        );
    }
}
#[test]
fn guarded_add_rechecks_cancellation_under_the_file_lock() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let fixture = Fixture::new();
    let project = ProjectMemory::load_or_create(&fixture.paths, &fixture.cwd, 5).unwrap();
    project
        .add(Entry::new("existing", "old", "old rationale"), 5)
        .unwrap();
    let path = project.memory_dir().join("memory.jsonl");
    let original = fs::read(&path).unwrap();
    let file = lock_for_write(project.memory_dir()).unwrap();
    let running = AtomicBool::new(true);
    std::thread::scope(|scope| {
        let (notify, arrived) = mpsc::channel();
        let task = scope.spawn(|| {
            BEFORE_WRITE_LOCK.set(Some(notify));
            project.add_if(Entry::new("existing", "new", "new rationale"), 10, || {
                running.load(Ordering::SeqCst)
            })
        });
        arrived.recv().unwrap();
        running.store(false, Ordering::SeqCst);
        drop(file);
        assert_eq!(task.join().unwrap().unwrap(), None);
    });
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(project.get("existing").unwrap().content, "old rationale");
}

#[test]
fn observe_stats_add_atomically_across_handles_and_preserve_invalid_files() {
    let fixture = Fixture::new();
    let first = fixture.open(1).unwrap();
    let second = fixture.open(1).unwrap();
    let start = Barrier::new(2);
    thread::scope(|scope| {
        let start = &start;
        for (project, seen, saved) in [(&first, 3, 2), (&second, 4, 1)] {
            scope.spawn(move || {
                start.wait();
                project.record_observe_session(seen, saved, 20).unwrap();
            });
        }
    });
    let stats = first.load_observe_stats().unwrap().unwrap();
    assert_eq!(
        (
            stats.sessions_observed,
            stats.candidates_seen,
            stats.candidates_saved
        ),
        (2, 7, 3)
    );
    assert_eq!(stats.updated_at, 20);

    let path = first.memory_dir().join(STATS);
    for bytes in [
        b"invalid json".as_slice(),
        br#"{"schema_version":2,"updated_at":1}"#,
    ] {
        fs::write(&path, bytes).unwrap();
        assert!(first.record_observe_session(1, 0, 30).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn browse_skips_corrupt_and_recovery_required_projects() {
    let fixture = Fixture::new();
    let good = fixture.open(10).unwrap();
    let root = fixture.paths.projects();
    let bad = root.join("aaaaaaaaaaaaaaaa").join("memory");
    let recovering = root.join("bbbbbbbbbbbbbbbb").join("memory");
    fs::create_dir_all(&bad).unwrap();
    fs::create_dir_all(&recovering).unwrap();
    fs::write(bad.join(MANIFEST), br#"{"schema_version":2}"#).unwrap();
    fs::write(recovering.join(INTENT), b"pending").unwrap();

    let browsed = ProjectMemory::browse_projects(&fixture.paths).unwrap();
    assert_eq!(
        browsed.iter().map(ProjectMemory::id).collect::<Vec<_>>(),
        [good.id()]
    );
    assert!(ProjectMemory::list_projects(&fixture.paths).is_err());
    assert_eq!(fs::read(recovering.join(INTENT)).unwrap(), b"pending");
    assert!(!recovering.join(WRITE_LOCK).exists());
    assert!(!bad.join(WRITE_LOCK).exists());
}
