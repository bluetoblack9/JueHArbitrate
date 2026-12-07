use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use arbitrate_core::paths::Paths;
use arbitrate_state::memory::{Entry, ProjectMemory};
use arbitrate_state::soul::{
    LCandidate, MAX_SOUL_TOKENS, Soul, estimate_tokens, evaluate_pending,
    format_l_candidates_markdown, merge_into_l, parse_l_markdown, truncate_soul_stable,
};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temp_dir() -> TempDir {
    let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("arbitrate-memory-soul-{}-{id}", std::process::id()));
    fs::create_dir_all(&path).unwrap();
    TempDir(path)
}

#[test]
fn soul_maintenance_preserves_custom_sections() {
    let dir = temp_dir();
    let path = dir.join("soul.md");
    fs::write(
        &path,
        "---\nschema_version: 1\nupdated_at: 10\n---\n\n# User profile\n\n## Stable\n\n- old trait\n\n## Notes\n\nKeep this note exactly.\n\n~~~md\n## Stable\nnot a real section\n~~~\n\n## Pending\n\n- old candidate\n",
    )
    .unwrap();

    let mut soul = Soul::load(&path).unwrap();
    soul.apply_maintenance(
        &[LCandidate {
            trait_text: "promoted trait".to_owned(),
            why: "cross-project evidence".to_owned(),
            sources: vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
            first_seen: Some(1),
            last_seen: Some(20),
        }],
        &[LCandidate {
            trait_text: "kept candidate".to_owned(),
            why: String::new(),
            sources: vec![],
            first_seen: None,
            last_seen: None,
        }],
        20,
    )
    .unwrap();
    let written = fs::read_to_string(path).unwrap();

    assert!(
        written.contains("## Notes\n\nKeep this note exactly."),
        "maintenance must preserve the complete custom section; got:\n{written}"
    );
    assert!(written.contains("~~~md\n## Stable\nnot a real section\n~~~"));
    let reopened = Soul::load(&dir.join("soul.md")).unwrap();
    assert!(reopened.stable.contains("promoted trait"));
    assert!(reopened.pending.contains("kept candidate"));
}

#[test]
fn soul_load_requires_valid_schema_frontmatter() {
    let dir = temp_dir();
    let path = dir.join("soul.md");
    fs::write(&path, "").unwrap();
    assert!(
        Soul::load(&path).is_err(),
        "an existing empty file is malformed, not missing"
    );
    fs::write(&path, "---\nschema_version: 9\n---\n").unwrap();
    assert!(Soul::load(&path).is_err());
}

#[test]
fn soul_set_sections_completes_missing_companion_and_ignores_fenced_headings() {
    let dir = temp_dir();
    let path = dir.join("soul.md");
    fs::write(
        &path,
        "---\nschema_version: 1\n---\n\nIntro stays.\n\n## StableX\n\nnot stable\n\n~~~md\n## Pending\nnot pending\n~~~\n\n## Stable（confirmed）\n\nold\n",
    )
    .unwrap();
    let mut soul = Soul::load(&path).unwrap();
    assert_eq!(soul.updated_at, 0);
    soul.set_sections("new stable", "new pending", 30);
    soul.save().unwrap();
    let written = fs::read_to_string(path).unwrap();
    assert!(written.contains("Intro stays."));
    assert!(written.contains("## StableX\n\nnot stable"));
    assert!(written.contains("~~~md\n## Pending\nnot pending\n~~~"));
    assert!(written.contains("## Stable（confirmed）\nnew stable"));
    assert!(written.contains("## Pending\n\nnew pending"));
}

#[test]
fn set_sections_keeps_crlf_preamble_verbatim_and_repairs_eof_heading() {
    let dir = temp_dir();
    let path = dir.join("soul.md");
    let prefix = "\r\n  User preamble stays verbatim.\r\n\r\n";
    fs::write(
        &path,
        format!("---\r\nschema_version: 1\r\n---\r\n{prefix}## Stable"),
    )
    .unwrap();
    let mut soul = Soul::load(&path).unwrap();
    soul.set_sections("new stable", "new pending", 31);
    soul.save().unwrap();
    let written = fs::read_to_string(path).unwrap();
    assert!(
        written.contains(&format!(
            "---\nschema_version: 1\nupdated_at: 31\n---\n{prefix}"
        )),
        "body prefix changed: {written:?}"
    );
    assert!(written.contains("## Stable\r\nnew stable\r\n"));
    assert!(written.contains("## Pending\n\nnew pending"));
}

#[test]
fn set_sections_preserves_preamble_immediately_after_frontmatter() {
    let dir = temp_dir();
    let path = dir.join("soul.md");
    fs::write(
        &path,
        "---\nschema_version: 1\n---\n# Preamble starts on the first body line\n\n## Stable\nold",
    )
    .unwrap();
    let mut soul = Soul::load(&path).unwrap();
    soul.set_sections("updated", "", 32);
    soul.save().unwrap();
    let written = fs::read_to_string(path).unwrap();
    assert!(
        written.starts_with("---\nschema_version: 1\nupdated_at: 32\n---\n"),
        "unexpected frontmatter: {written:?}"
    );
    assert!(written.contains("---\n# Preamble starts on the first body line"));
    assert!(written.contains("## Stable\nupdated"));
}

#[test]
fn apply_maintenance_keeps_full_stable_on_disk_and_limits_only_prompt_copy() {
    let dir = temp_dir();
    let path = dir.join("soul.md");
    let stable = (0..80)
        .map(|i| format!("- 持久偏好{i}保留在用户画像磁盘内容中"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(
        &path,
        format!("---\nschema_version: 1\n---\n\n## Stable\n\n{stable}\n\n## Pending\n"),
    )
    .unwrap();
    let mut soul = Soul::load(&path).unwrap();
    soul.apply_maintenance(&[], &[], 40).unwrap();
    let reopened = Soul::load(&path).unwrap();
    assert!(reopened.stable.contains("持久偏好79"));
    assert!(estimate_tokens(&reopened.stable_for_prompt()) <= MAX_SOUL_TOKENS);
}

#[test]
fn stable_truncation_drops_whole_cjk_bullets_within_budget() {
    let long = (0..60)
        .map(|i| format!("- 第{i}条用户偏好内容用于验证长文本截断边界"))
        .collect::<Vec<_>>()
        .join("\n");
    let result = truncate_soul_stable(&long);
    assert!(estimate_tokens(&result) <= MAX_SOUL_TOKENS + 5);
    assert!(result.contains("truncated"));
}

#[test]
fn truncation_caps_oversized_preamble_without_bullets() {
    let oversized = "界".repeat(4_000);
    let result = truncate_soul_stable(&oversized);
    assert!(estimate_tokens(&result) <= MAX_SOUL_TOKENS);
}

#[test]
fn l_candidate_merge_is_sorted_deduplicated_and_stable() {
    let existing =
        "- **prefers explicit errors**\n  - 来源 / why: seen in reviews\n  - sources: beta, alpha";
    let incoming = [LCandidate {
        trait_text: "prefers explicit errors".to_owned(),
        why: "seen in reviews".to_owned(),
        sources: vec!["alpha".to_owned(), "gamma".to_owned()],
        first_seen: None,
        last_seen: None,
    }];
    let merged = merge_into_l(existing, &incoming);
    assert_eq!(merged, merge_into_l(existing, &incoming));
    let parsed = parse_l_markdown(&merged);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].sources, ["alpha", "beta", "gamma"]);
    assert_eq!(parsed[0].why, "seen in reviews");
    assert_eq!(format_l_candidates_markdown(&parsed), merged);
}

#[test]
fn pending_candidates_promote_keep_and_expire_by_evidence_age() {
    let now = 3_000_000_000;
    let markdown = format_l_candidates_markdown(&[
        LCandidate {
            trait_text: "promotable".to_owned(),
            why: String::new(),
            sources: vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
            first_seen: Some(now - 20 * 86_400),
            last_seen: Some(now - 4 * 86_400),
        },
        LCandidate {
            trait_text: "fresh".to_owned(),
            why: String::new(),
            sources: vec![],
            first_seen: None,
            last_seen: None,
        },
        LCandidate {
            trait_text: "expired".to_owned(),
            why: String::new(),
            sources: vec![],
            first_seen: Some(now - 60 * 86_400),
            last_seen: Some(now - 31 * 86_400),
        },
    ]);
    let evaluation = evaluate_pending(&markdown, now);
    assert_eq!(
        evaluation
            .promoted
            .iter()
            .map(|c| c.trait_text.as_str())
            .collect::<Vec<_>>(),
        ["promotable"]
    );
    assert_eq!(
        evaluation
            .kept
            .iter()
            .map(|c| c.trait_text.as_str())
            .collect::<Vec<_>>(),
        ["fresh"]
    );
    assert_eq!(
        evaluation
            .dropped
            .iter()
            .map(|c| c.trait_text.as_str())
            .collect::<Vec<_>>(),
        ["expired"]
    );
}

#[test]
fn memory_restart_gc_archive_autopromote_and_readonly_load() {
    let dir = temp_dir();
    let project = dir.join("project");
    fs::create_dir_all(&project).unwrap();
    let project = arbitrate_core::paths::canonical_project_root(&project).unwrap();
    let paths = Paths::from_root(dir.join("state"));
    let memory = ProjectMemory::load_or_create(&paths, &project, 1).unwrap();
    let mut auto = Entry::new("automatic", "auto", "promotes after three observations");
    auto.auto_sourced = true;
    auto.pinned = true;
    memory.add(auto.clone(), 2).unwrap();
    memory.add(auto.clone(), 3).unwrap();
    memory.add(auto.clone(), 4).unwrap();
    let promoted = memory.add(auto, 5).unwrap();
    assert!(!promoted.auto_sourced);

    memory
        .add(Entry::new("archive-me", "old", "archive persists"), 5)
        .unwrap();
    memory.archive("archive-me", Some("test"), 6).unwrap();
    assert_eq!(memory.load_archived().unwrap().len(), 1);

    let first_gc_at = 120 * 86_400;
    let mut gc_entry = Entry::new("gc-me", "old", "survives delayed GC archive");
    gc_entry.created_at = 10;
    gc_entry.last_recalled_at = 10;
    memory.add(gc_entry, 10).unwrap();
    let first_gc = memory.run_gc_with_half_life(first_gc_at, 1).unwrap();
    assert_eq!(first_gc.marked_stale, 1);

    drop(memory);
    let memory = ProjectMemory::load_or_create(&paths, &project, first_gc_at + 1).unwrap();
    assert_eq!(memory.get("gc-me").unwrap().stale_since, Some(first_gc_at));
    let archive_gc = memory
        .run_gc_with_half_life(first_gc_at + 60 * 86_400, 1)
        .unwrap();
    assert_eq!(archive_gc.archived, 1);
    let archived_gc = memory
        .load_archived()
        .unwrap()
        .into_iter()
        .find(|entry| entry.name == "gc-me")
        .unwrap();
    assert_eq!(archived_gc.content, "survives delayed GC archive");
    assert_eq!(archived_gc.archive_reason.as_deref(), Some("decay-gc"));

    let readonly = ProjectMemory::load_read_only(&paths, &project)
        .unwrap()
        .unwrap();
    assert!(!readonly.get("automatic").unwrap().auto_sourced);
    let before = fs::read(readonly.memory_dir().join("memory.jsonl")).unwrap();
    drop(readonly);
    let readonly = ProjectMemory::load_read_only(&paths, &project)
        .unwrap()
        .unwrap();
    assert_eq!(
        fs::read(readonly.memory_dir().join("memory.jsonl")).unwrap(),
        before
    );
}
