use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use arbitrate_core::paths::{Paths, canonical_project_root, project_id};
use arbitrate_state::checkpoint::{
    CheckpointConfig, CheckpointError, CheckpointManager, MAX_JSONL_LINE_BYTES,
};
use arbitrate_state::memory::{
    DreamState, MemoryError, ProjectMemory, parse_project_id_marker, resolve_memory_project_id,
};
use arbitrate_state::skill::{SkillError, read_install_record_strict};
use arbitrate_state::skillstats::read_stats;
use arbitrate_state::soul::{Soul, SoulError};

struct Fixture {
    root: PathBuf,
    project: PathBuf,
    paths: Paths,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "arbitrate-corruption-state-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        let project = canonical_project_root(&project).unwrap();
        let paths = Paths::from_root(root.join("state"));
        Self {
            root,
            project,
            paths,
        }
    }

    fn checkpoint(&self) -> CheckpointManager {
        CheckpointManager::new(CheckpointConfig {
            root: self.paths.root().to_owned(),
            session_id: "20261204-000000-0123456789abcdef".into(),
            project_abs: self.project.clone(),
            cwd: self.project.clone(),
            keep_on_exit: true,
            sink: None,
            git: None,
            clock: None,
        })
    }

    fn memory(&self) -> ProjectMemory {
        ProjectMemory::load_or_create(&self.paths, &self.project, 10).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

enum Corruption {
    Missing,
    Version,
    Json,
    LineLimit,
}

fn check_memory(path: &Path, line: Option<usize>, corruption: Corruption, error: MemoryError) {
    match (corruption, error) {
        (
            Corruption::Missing,
            MemoryError::MissingSchemaVersion {
                path: actual,
                line: at,
            },
        ) => {
            assert_eq!((actual.as_path(), at), (path, line));
        }
        (
            Corruption::Version,
            MemoryError::InvalidSchemaVersion {
                path: actual,
                line: at,
                found: 99,
            },
        ) => {
            assert_eq!((actual.as_path(), at), (path, line));
        }
        (
            Corruption::Json,
            MemoryError::CorruptJson {
                path: actual,
                line: at,
                ..
            },
        ) => {
            assert_eq!((actual.as_path(), at), (path, line));
        }
        (
            Corruption::LineLimit,
            MemoryError::LineTooLong {
                path: actual,
                line: at,
                limit: MAX_JSONL_LINE_BYTES,
            },
        ) => {
            assert_eq!((actual.as_path(), Some(at)), (path, line));
        }
        (_, error) => panic!(
            "unexpected corruption result for {}: {error}",
            path.display()
        ),
    }
}

fn corrupt_input(mut check: impl FnMut(&[u8], Corruption), line_limit: bool) {
    for (bytes, corruption) in [
        (&b"{}"[..], Corruption::Missing),
        (&br#"{"schema_version":99}"#[..], Corruption::Version),
        (&b"{"[..], Corruption::Json),
    ] {
        check(bytes, corruption);
    }
    if line_limit {
        check(&vec![b'x'; MAX_JSONL_LINE_BYTES + 1], Corruption::LineLimit);
    }
}

#[test]
fn manifest_and_observe_stats_reject_structural_and_version_corruption() {
    let fixture = Fixture::new();
    let memory = fixture.memory();
    let manifest = memory.memory_dir().join("manifest.json");
    let original = fs::read(&manifest).unwrap();
    corrupt_input(
        |bytes, corruption| {
            fs::write(&manifest, bytes).unwrap();
            let error = ProjectMemory::load_read_only(&fixture.paths, &fixture.project)
                .err()
                .unwrap();
            check_memory(&manifest, None, corruption, error);
            assert_eq!(fs::read(&manifest).unwrap(), bytes);
        },
        false,
    );
    fs::write(&manifest, original).unwrap();

    let observed = memory.memory_dir().join("observe-stats.json");
    corrupt_input(
        |bytes, corruption| {
            fs::write(&observed, bytes).unwrap();
            let error = memory.load_observe_stats().unwrap_err();
            check_memory(&observed, None, corruption, error);
            assert_eq!(fs::read(&observed).unwrap(), bytes);
        },
        false,
    );
}

#[test]
fn active_and_archived_memory_reject_corrupt_and_oversized_rows() {
    let fixture = Fixture::new();
    let memory = fixture.memory();
    let active = memory.memory_dir().join("memory.jsonl");
    corrupt_input(
        |bytes, corruption| {
            fs::write(&active, bytes).unwrap();
            let error = ProjectMemory::load_read_only(&fixture.paths, &fixture.project)
                .err()
                .unwrap();
            check_memory(&active, Some(1), corruption, error);
            assert_eq!(fs::read(&active).unwrap(), bytes);
        },
        true,
    );
    fs::write(&active, b"").unwrap();

    let archive = memory.memory_dir().join("archived.jsonl");
    corrupt_input(
        |bytes, corruption| {
            fs::write(&archive, bytes).unwrap();
            let error = memory.load_archived().unwrap_err();
            check_memory(&archive, Some(1), corruption, error);
            assert_eq!(fs::read(&archive).unwrap(), bytes);
        },
        true,
    );
}

#[test]
fn dream_state_preserves_bad_json_and_missing_or_unknown_versions() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.paths.root()).unwrap();
    let path = DreamState::path(&fixture.paths);
    corrupt_input(
        |bytes, corruption| {
            fs::write(&path, bytes).unwrap();
            check_memory(
                &path,
                None,
                corruption,
                DreamState::load(&fixture.paths).unwrap_err(),
            );
            assert_eq!(fs::read(&path).unwrap(), bytes);
        },
        false,
    );
}

#[test]
fn project_id_markers_require_sixteen_lowercase_hex_bytes_and_lf() {
    let fixture = Fixture::new();
    let dir = fixture.project.join(".arbitrate");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("project-id");
    for bytes in [
        &b"0011223344556677"[..],
        &b"0011223344556677\r\n"[..],
        &b"00112233445566FF\n"[..],
        &b"../escape\n"[..],
    ] {
        fs::write(&path, bytes).unwrap();
        assert_eq!(parse_project_id_marker(bytes), None);
        assert_eq!(
            resolve_memory_project_id(&fixture.project),
            project_id(&fixture.project)
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn existing_soul_has_strict_frontmatter_schema_and_time() {
    let fixture = Fixture::new();
    let path = fixture.root.join("soul.md");
    for (bytes, kind) in [
        (&b""[..], "no frontmatter"),
        (&b"## Stable\n- Some text\n"[..], "no frontmatter"),
        (&b"---\nupdated_at: 1\n---\n"[..], "missing version"),
        (&b"---\nschema_version: 2\n---\n"[..], "unknown version"),
        (
            &b"---\nschema_version: 1\nupdated_at: yesterday\n---\n"[..],
            "bad time",
        ),
    ] {
        fs::write(&path, bytes).unwrap();
        let error = Soul::load(&path).unwrap_err();
        assert!(
            matches!(
                (kind, &error),
                ("no frontmatter", SoulError::MissingFrontmatter(_))
                    | ("missing version", SoulError::MissingSchemaVersion(_))
                    | ("unknown version", SoulError::InvalidSchemaVersion { .. })
                    | ("bad time", SoulError::InvalidUpdatedAt { .. })
            ),
            "unexpected soul error {error}"
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn checkpoint_jsonl_variants_keep_corrupt_and_oversized_rows() {
    let fixture = Fixture::new();
    let manager = fixture.checkpoint();
    let git_index = manager.checkpoint_dir().unwrap().join("checkpoints.jsonl");
    let file_index = manager.file_checkpoint_dir().unwrap().join("index.jsonl");
    fs::create_dir_all(file_index.parent().unwrap()).unwrap();
    for (path, git) in [(&git_index, true), (&file_index, false)] {
        corrupt_input(
            |bytes, corruption| {
                fs::write(path, bytes).unwrap();
                let error = if git {
                    manager.list_git_checkpoints().unwrap_err()
                } else {
                    manager.file_events().unwrap_err()
                };
                assert!(
                    matches!((corruption, &error),
                        (Corruption::Missing, CheckpointError::MissingSchemaVersion { path: actual, line: 1 })
                        | (Corruption::Version, CheckpointError::InvalidSchemaVersion { path: actual, line: 1, found: 99 })
                        | (Corruption::Json, CheckpointError::CorruptJson { path: actual, line: 1, .. })
                        | (Corruption::LineLimit, CheckpointError::LineTooLong { path: actual, line: 1, limit: MAX_JSONL_LINE_BYTES })
                        if actual == path
                    ),
                    "unexpected checkpoint error {error}"
                );
                assert_eq!(fs::read(path).unwrap(), bytes);
            },
            true,
        );
    }
}

#[test]
fn installed_sidecar_reports_bad_json_version_and_source_type() {
    let fixture = Fixture::new();
    let path = fixture.root.join(".install.json");
    for input in [
        &b"{"[..],
        &br#"{"schema_version":8,"name":"demo","source_type":"local","source":"demo","installed_at":5,"updated_at":8}"#[..],
        &br#"{"schema_version":1,"name":"demo","source_type":"directory","source":"demo","installed_at":5,"updated_at":8}"#[..],
    ] {
        fs::write(&path, input).unwrap();
        assert!(matches!(
            read_install_record_strict(&path),
            Err(SkillError::InvalidInstallSidecar { path: actual, .. }) if actual == path
        ));
        assert_eq!(fs::read(&path).unwrap(), input);
    }
}

#[test]
fn skill_stats_keeps_valid_rows_and_warns_once_per_bad_row() {
    let fixture = Fixture::new();
    let path = fixture.root.join(".stats.jsonl");
    let bytes = concat!(
        "{\"schema_version\":1,\"ts\":10,\"skill\":\"first\"}\n",
        "{\n",
        "{\"ts\":20,\"skill\":\"version-not-set\"}\n",
        "{\"schema_version\":99,\"ts\":30,\"skill\":\"future\"}\n",
        "{\"schema_version\":1,\"ts\":40,\"skill\":\"\"}\n",
        "{\"schema_version\":1,\"ts\":50,\"skill\":\"last\"}\n",
    );
    fs::write(&path, bytes).unwrap();
    let report = read_stats(&path).unwrap();
    let names: Vec<_> = report
        .entries
        .iter()
        .map(|entry| entry.skill.as_str())
        .collect();
    assert_eq!(names, ["first", "last"]);
    assert_eq!(report.corrupt_lines, 4);
    assert_eq!(report.warnings.len(), 4);
    assert_eq!(fs::read(&path).unwrap(), bytes.as_bytes());
}
