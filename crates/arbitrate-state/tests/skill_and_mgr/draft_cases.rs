use std::fs;
use std::sync::Arc;

use arbitrate_state::skill;
use arbitrate_state::skillmgr::*;

use super::TestDir;

fn skill_md(name: &str) -> Vec<u8> {
    format!("---\nname: {name}\ndescription: generated draft\n---\n\nOriginal body\n").into_bytes()
}

fn sidecar() -> DraftSidecar {
    DraftSidecar {
        schema_version: 0,
        created_at: 0,
        updated_at: 0,
        status: String::new(),
        recurrence: 0,
        suggested_scope: String::new(),
        sources: Vec::new(),
        evidence: Vec::new(),
        filter_trace: Vec::new(),
        generator: None,
    }
}

#[test]
fn create_scaffold_is_loadable_and_documents_installation() {
    let tmp = TestDir::new();
    let user_dir = tmp.0.join("skills");
    let result = create(&CreateOptions {
        name: "loadable".into(),
        description: "Use it for: long tasks\n---\ncontinue reading".into(),
        user_dir: Some(user_dir.clone()),
        ..CreateOptions::default()
    })
    .unwrap();

    assert_eq!(result.name, "loadable");
    assert_eq!(result.dir, user_dir.join("loadable"));
    let data = fs::read(result.dir.join("SKILL.md")).unwrap();
    let skill = skill::parse(&data, "test").unwrap();
    assert_eq!(skill.name, "loadable");
    assert_eq!(skill.version, "0.1.0");
    assert_eq!(
        skill.description,
        "Use it for: long tasks --- continue reading"
    );
    assert_eq!(
        fs::read(result.dir.join("references/.gitkeep")).unwrap(),
        b""
    );
    let readme = fs::read_to_string(result.dir.join("README.md")).unwrap();
    assert!(readme.contains("arbitrate skill install ./loadable"));
}

#[test]
fn project_write_only_publishes_original_skill_bytes() {
    let tmp = TestDir::new();
    let md = skill_md("direct");
    let dir = write_project_skill(&WriteProjectOptions {
        project_dir: Some(tmp.0.clone()),
        name: "direct".into(),
        md: md.clone(),
    })
    .unwrap();

    assert_eq!(dir, tmp.0.join(".arbitrate/skills/direct"));
    assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), md);
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
}

#[test]
fn write_draft_publishes_markdown_and_versioned_sidecar() {
    let tmp = TestDir::new();
    let user_dir = tmp.0.join("skills");
    let store = DraftStore::new(user_dir.clone(), Some(Arc::new(|| 50)));
    let md = skill_md("first-draft");
    let dir = store.write_draft(&md, sidecar()).unwrap();

    assert_eq!(dir, user_dir.join(".drafts/first-draft"));
    assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), md);
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join(".distill.json")).unwrap()).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "schema_version": 1,
            "created_at": 50,
            "updated_at": 50,
            "status": "reviewable",
            "recurrence": 1,
            "suggested_scope": "project"
        })
    );
}

#[test]
fn create_prefers_explicit_target_then_project_target() {
    let tmp = TestDir::new();
    let project = tmp.0.join("project");
    let user_dir = tmp.0.join("skills");
    let explicit = tmp.0.join("explicit");
    let mut options = CreateOptions {
        name: "scaffold".into(),
        description: "trigger".into(),
        into: Some(explicit.clone()),
        project: true,
        project_dir: Some(project.clone()),
        user_dir: Some(user_dir.clone()),
    };
    assert_eq!(create(&options).unwrap().dir, explicit.join("scaffold"));
    assert!(!project.exists());
    assert!(!user_dir.exists());
    options.into = None;
    assert_eq!(
        create(&options).unwrap().dir,
        project.join(".arbitrate/skills/scaffold")
    );
    assert!(!user_dir.exists());
}

#[test]
fn create_rejects_invalid_requests_before_creating_the_parent() {
    let tmp = TestDir::new();
    let user_dir = tmp.0.join("skills");
    for name in [
        "",
        "UPPER",
        "with space",
        "1numeric",
        "-leading",
        "../escape",
        "a_b",
        "a.b",
    ] {
        assert!(
            matches!(
                create(&CreateOptions {
                    name: name.into(),
                    description: "trigger".into(),
                    user_dir: Some(user_dir.clone()),
                    ..CreateOptions::default()
                }),
                Err(SkillMgrError::InvalidName(_))
            ),
            "{name}"
        );
        assert!(!user_dir.exists());
    }
    assert!(matches!(
        create(&CreateOptions {
            name: "valid".into(),
            description: " \t\n".into(),
            user_dir: Some(user_dir.clone()),
            ..CreateOptions::default()
        }),
        Err(SkillMgrError::InvalidInput(_))
    ));
    assert!(!user_dir.exists());
}

#[test]
fn create_and_write_project_preserve_existing_entries() {
    let tmp = TestDir::new();
    let parent = tmp.0.join(".arbitrate/skills");
    let target = parent.join("taken");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("SKILL.md"), b"author data").unwrap();
    let result = create(&CreateOptions {
        name: "taken".into(),
        description: "different".into(),
        into: Some(parent),
        ..CreateOptions::default()
    });
    assert!(matches!(result, Err(SkillMgrError::AlreadyExists(path)) if path == target));
    let result = write_project_skill(&WriteProjectOptions {
        project_dir: Some(tmp.0.clone()),
        name: "taken".into(),
        md: skill_md("taken"),
    });
    assert!(matches!(result, Err(SkillMgrError::AlreadyExists(path)) if path == target));
    assert_eq!(fs::read(target.join("SKILL.md")).unwrap(), b"author data");
    assert_eq!(fs::read_dir(target).unwrap().count(), 1);
}

#[test]
fn project_write_rejects_bad_name_or_document_without_writes() {
    let tmp = TestDir::new();
    for (name, md, matches_error) in [
        ("../escape", b"not markdown".to_vec(), "name"),
        ("valid", b"not markdown".to_vec(), "skill"),
        ("valid", skill_md("different"), "mismatch"),
    ] {
        let error = write_project_skill(&WriteProjectOptions {
            project_dir: Some(tmp.0.clone()),
            name: name.into(),
            md,
        })
        .unwrap_err();
        let kind = match error {
            SkillMgrError::InvalidName(_) => "name",
            SkillMgrError::InvalidSkill(_) => "skill",
            SkillMgrError::NameMismatch { expected, actual } => {
                assert_eq!(expected, "valid");
                assert_eq!(actual, "different");
                "mismatch"
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(kind, matches_error);
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 0);
    }
}

#[test]
fn create_and_project_write_leave_obstructing_file_intact() {
    let tmp = TestDir::new();
    let obstruction = tmp.0.join(".arbitrate");
    fs::write(&obstruction, b"not a directory").unwrap();
    assert!(
        create(&CreateOptions {
            name: "blocked".into(),
            description: "trigger".into(),
            project: true,
            project_dir: Some(tmp.0.clone()),
            ..CreateOptions::default()
        })
        .is_err()
    );
    assert!(
        write_project_skill(&WriteProjectOptions {
            project_dir: Some(tmp.0.clone()),
            name: "blocked".into(),
            md: skill_md("blocked"),
        })
        .is_err()
    );
    assert_eq!(fs::read(obstruction).unwrap(), b"not a directory");
    assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 1);
}

#[test]
fn draft_writes_require_loadable_markdown_and_refuse_replacement() {
    let tmp = TestDir::new();
    let store = DraftStore::new(tmp.0.join("skills"), Some(Arc::new(|| 50)));
    assert!(matches!(
        store.write_draft(b"broken", sidecar()),
        Err(SkillMgrError::InvalidSkill(_))
    ));
    assert!(!store.drafts_dir().exists());
    let dir = store.write_draft(&skill_md("draft"), sidecar()).unwrap();
    fs::write(dir.join("SKILL.md"), b"human edit").unwrap();
    assert!(matches!(
        store.write_draft(&skill_md("draft"), sidecar()),
        Err(SkillMgrError::AlreadyExists(path)) if path == dir
    ));
    assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), b"human edit");
}

#[test]
fn draft_reads_and_mutations_validate_names_before_inspecting_the_store() {
    let tmp = TestDir::new();
    let store = DraftStore::new(tmp.0.join("skills"), None);
    assert!(store.list_all_drafts().unwrap().is_empty());
    assert!(store.list_drafts().unwrap().is_empty());
    assert!(store.gc_drafts(50, 0, 0).unwrap().is_empty());
    for name in ["../outside", "UPPER", "a\\b", "a:b", ""] {
        assert!(matches!(
            store.read_draft(name),
            Err(SkillMgrError::InvalidName(_))
        ));
        assert!(matches!(
            store.delete_draft(name),
            Err(SkillMgrError::InvalidName(_))
        ));
        assert!(matches!(
            store.strengthen_draft(name, source("", ""), &[], &[]),
            Err(SkillMgrError::InvalidName(_))
        ));
    }
    assert!(matches!(
        store.read_draft("missing"),
        Err(SkillMgrError::NotFound(_))
    ));
    assert!(matches!(
        store.delete_draft("missing"),
        Err(SkillMgrError::NotFound(_))
    ));
    assert!(!store.drafts_dir().exists());
}

#[test]
fn draft_inbox_filters_weak_and_sorts_equal_timestamps_by_name() {
    let tmp = TestDir::new();
    let store = DraftStore::new(tmp.0.join("skills"), Some(Arc::new(|| 100)));
    for (name, created_at, status) in [
        ("zulu", 10, "reviewable"),
        ("alpha", 10, "reviewable"),
        ("weak", 15, "weak"),
        ("older", 5, "reviewable"),
    ] {
        let side = DraftSidecar {
            created_at,
            status: status.into(),
            sources: vec![source("session", "project")],
            filter_trace: vec![trace("L2")],
            ..sidecar()
        };
        store.write_draft(&skill_md(name), side).unwrap();
    }
    fs::create_dir(store.drafts_dir().join(".hidden")).unwrap();
    fs::write(store.drafts_dir().join("stray"), b"not a directory").unwrap();
    let all = store.list_all_drafts().unwrap();
    assert_eq!(
        all.iter()
            .map(|draft| draft.name.as_str())
            .collect::<Vec<_>>(),
        ["older", "alpha", "zulu", "weak"]
    );
    let inbox = store.list_drafts().unwrap();
    assert_eq!(
        inbox
            .iter()
            .map(|draft| draft.name.as_str())
            .collect::<Vec<_>>(),
        ["older", "alpha", "zulu"]
    );
    assert_eq!(inbox[0].sources, [source("session", "project")]);
    assert_eq!(inbox[0].filter_trace, [trace("L2")]);
    assert_eq!(inbox[0].description, "generated draft");
    let detail = store.read_draft("older").unwrap();
    assert_eq!(detail.md, skill_md("older"));
    assert_eq!(detail.info, inbox[0]);
    assert_eq!(detail.side.unwrap().created_at, 5);
}

#[test]
fn drafts_are_invisible_to_the_skill_loader_and_deletable() {
    let tmp = TestDir::new();
    let user = tmp.0.join("skills");
    let store = DraftStore::new(user.clone(), None);
    let dir = store
        .write_draft(&skill_md("private-draft"), sidecar())
        .unwrap();
    let (skills, stats) = skill::load(&skill::LoadOptions {
        project_dir: Some(tmp.0.clone()),
        user_skills_dir: Some(user),
    });
    assert!(stats.errors.is_empty());
    assert!(skills.get("private-draft").is_none());
    assert_eq!(store.delete_draft("private-draft").unwrap(), dir);
    assert!(store.list_all_drafts().unwrap().is_empty());
    assert!(matches!(
        store.delete_draft("private-draft"),
        Err(SkillMgrError::NotFound(_))
    ));
}

fn source(session: &str, project: &str) -> DraftSource {
    DraftSource {
        session_id: session.into(),
        project_id: project.into(),
        at: 1,
    }
}

fn trace(stage: &str) -> FilterTraceEntry {
    FilterTraceEntry {
        stage: stage.into(),
        verdict: "PASS".into(),
        reason: String::new(),
    }
}

#[test]
fn bad_draft_sidecars_degrade_on_read_and_stay_untouched_on_strengthen() {
    let tmp = TestDir::new();
    let store = DraftStore::new(tmp.0.join("skills"), Some(Arc::new(|| 50)));
    let dir = store.write_draft(&skill_md("corrupt"), sidecar()).unwrap();
    let path = dir.join(".distill.json");
    fs::remove_file(&path).unwrap();
    let bad_records = [
        "",
        "{",
        "[]",
        "[1,1,1]",
        r#"{"created_at":1,"updated_at":2}"#,
        r#"{"schema_version":99,"created_at":1,"updated_at":2}"#,
        r#"{"schema_version":1,"created_at":"1","updated_at":2}"#,
        r#"{"schema_version":1,"created_at":1,"updated_at":2} {}"#,
        r#"{"schema_version":1,"created_at":1,"created_at":2,"updated_at":2}"#,
        r#"{"schema_version":1,"created_at":1,"updated_at":2,"sources":[["session","project",1]]}"#,
        r#"{"schema_version":1,"created_at":1,"updated_at":2,"sources":[{"session_id":"a","session_id":"b"}]}"#,
    ];

    for bytes in [None].into_iter().chain(bad_records.into_iter().map(Some)) {
        if let Some(bytes) = bytes {
            fs::write(&path, bytes).unwrap();
        }
        let detail = store.read_draft("corrupt").unwrap();
        assert_eq!(detail.md, skill_md("corrupt"));
        assert_eq!(detail.info.status, "(no sidecar)");
        assert_eq!(detail.info.suggested_scope, "project");
        assert_eq!(detail.side, None);
        assert_eq!(store.list_drafts().unwrap(), [detail.info]);
        let result = store.strengthen_draft("corrupt", source("new", "project"), &[], &[]);
        if let Some(bytes) = bytes {
            assert!(
                matches!(result, Err(SkillMgrError::InvalidSidecar { path: found, .. }) if found == path),
                "{bytes}"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
        } else {
            assert!(matches!(result, Err(SkillMgrError::MissingSidecar(found)) if found == path));
            assert!(!path.exists());
        }
    }
    assert_eq!(store.delete_draft("corrupt").unwrap(), dir);
}

#[test]
fn strengthening_deduplicates_sessions_and_preserves_author_content() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let tmp = TestDir::new();
    let clock = Arc::new(AtomicI64::new(100));
    let clock_for_store = Arc::clone(&clock);
    let store = DraftStore::new(
        tmp.0.join("skills"),
        Some(Arc::new(move || clock_for_store.load(Ordering::SeqCst))),
    );
    let initial_side = DraftSidecar {
        status: "weak".into(),
        sources: vec![source("initial", "one")],
        evidence: vec!["original evidence".into()],
        filter_trace: vec![trace("L2")],
        generator: Some(DraftGenerator {
            model: "seed".into(),
            prompt_rev: "r1".into(),
        }),
        ..sidecar()
    };
    let dir = store.write_draft(&skill_md("draft"), initial_side).unwrap();
    let path = dir.join(".distill.json");
    let mut side: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    side["future_field"] = serde_json::json!({"keep": true});
    side["sources"][0]["label"] = serde_json::json!("keep");
    fs::write(&path, serde_json::to_vec_pretty(&side).unwrap()).unwrap();
    fs::write(dir.join("SKILL.md"), "Human-edited body").unwrap();
    let original = fs::read(&path).unwrap();
    clock.store(120, Ordering::SeqCst);
    let duplicate = store
        .strengthen_draft(
            "draft",
            source("initial", "two"),
            &["ignore".into()],
            &[trace("human")],
        )
        .unwrap();
    assert_eq!(duplicate.updated_at, 100);
    assert_eq!(duplicate.recurrence, 1);
    assert_eq!(fs::read(&path).unwrap(), original);

    let strengthened = store
        .strengthen_draft(
            "draft",
            source("second", "two"),
            &["new evidence".into()],
            &[trace("L3")],
        )
        .unwrap();
    assert_eq!(strengthened.created_at, 100);
    assert_eq!(strengthened.updated_at, 120);
    assert_eq!(strengthened.recurrence, 2);
    assert_eq!(strengthened.status, "reviewable");
    assert_eq!(strengthened.suggested_scope, "user");
    assert_eq!(
        strengthened.sources,
        [source("initial", "one"), source("second", "two")]
    );
    assert_eq!(strengthened.evidence, ["original evidence", "new evidence"]);
    assert_eq!(strengthened.filter_trace, [trace("L2"), trace("L3")]);
    assert_eq!(strengthened.generator.unwrap().model, "seed");
    let persisted: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(persisted["future_field"], side["future_field"]);
    assert_eq!(persisted["sources"][0]["label"], "keep");
    assert_eq!(
        fs::read(dir.join("SKILL.md")).unwrap(),
        b"Human-edited body"
    );
    for recurrence in [3, 4] {
        assert_eq!(
            store
                .strengthen_draft("draft", source("", ""), &[], &[])
                .unwrap()
                .recurrence,
            recurrence
        );
    }
}

#[test]
fn gc_expires_by_updated_time_then_caps_by_creation_time() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let tmp = TestDir::new();
    let clock = Arc::new(AtomicI64::new(1));
    let clock_for_store = Arc::clone(&clock);
    let store = DraftStore::new(
        tmp.0.join("skills"),
        Some(Arc::new(move || clock_for_store.load(Ordering::SeqCst))),
    );
    for (name, created_at, updated_at) in [
        ("expired", 1, 49),
        ("ties-z", 3, 80),
        ("ties-a", 3, 90),
        ("recently-strengthened", 2, 100),
        ("ttl-boundary", 6, 50),
    ] {
        clock.store(updated_at, Ordering::SeqCst);
        store
            .write_draft(
                &skill_md(name),
                DraftSidecar {
                    created_at,
                    status: "weak".into(),
                    ..sidecar()
                },
            )
            .unwrap();
    }
    let fallback = store
        .drafts_dir()
        .join("recently-strengthened/.distill.json");
    let mut side: serde_json::Value =
        serde_json::from_slice(&fs::read(&fallback).unwrap()).unwrap();
    side["updated_at"] = serde_json::json!(0);
    side["created_at"] = serde_json::json!(60);
    fs::write(&fallback, serde_json::to_vec(&side).unwrap()).unwrap();
    assert_eq!(store.gc_drafts(100, 50, 3).unwrap(), ["expired", "ties-a"]);
    assert_eq!(
        store
            .list_all_drafts()
            .unwrap()
            .iter()
            .map(|draft| draft.name.as_str())
            .collect::<Vec<_>>(),
        ["ties-z", "ttl-boundary", "recently-strengthened"]
    );
}

#[cfg(unix)]
#[test]
fn skill_scaffold_and_drafts_have_private_unix_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TestDir::new();
    let user_dir = tmp.0.join("new/skills");
    let result = create(&CreateOptions {
        name: "private".into(),
        description: "trigger".into(),
        user_dir: Some(user_dir.clone()),
        ..CreateOptions::default()
    })
    .unwrap();
    let store = DraftStore::new(user_dir.clone(), None);
    let draft = store.write_draft(&skill_md("draft"), sidecar()).unwrap();
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    for directory in [
        &user_dir,
        &result.dir,
        &result.dir.join("references"),
        &store.drafts_dir(),
        &draft,
    ] {
        assert_eq!(mode(directory), 0o700, "{directory:?}");
    }
    for document in [
        result.dir.join("SKILL.md"),
        result.dir.join("README.md"),
        result.dir.join("references/.gitkeep"),
        draft.join("SKILL.md"),
        draft.join(".distill.json"),
    ] {
        assert_eq!(mode(&document), 0o600, "{document:?}");
    }
}

#[cfg(unix)]
#[test]
fn draft_and_scaffold_operations_do_not_follow_occupied_name_symlinks() {
    use std::os::unix::fs::symlink;

    let tmp = TestDir::new();
    let parent = tmp.0.join(".arbitrate/skills");
    let target = parent.join("linked");
    let missing = tmp.0.join("uncreated");
    fs::create_dir_all(&parent).unwrap();
    symlink(&missing, &target).unwrap();
    assert!(matches!(create(&CreateOptions {
        name: "linked".into(),
        description: "trigger".into(),
        into: Some(parent.clone()),
        ..CreateOptions::default()
    }), Err(SkillMgrError::AlreadyExists(path)) if path == target));
    assert!(matches!(write_project_skill(&WriteProjectOptions {
        project_dir: Some(tmp.0.clone()),
        name: "linked".into(),
        md: skill_md("linked")
    }), Err(SkillMgrError::AlreadyExists(path)) if path == target));
    let store = DraftStore::new(parent, None);
    fs::create_dir(store.drafts_dir()).unwrap();
    symlink(&missing, store.drafts_dir().join("linked")).unwrap();
    assert!(matches!(
        store.write_draft(&skill_md("linked"), sidecar()),
        Err(SkillMgrError::AlreadyExists(_))
    ));
    assert!(store.list_all_drafts().unwrap().is_empty());
    assert!(store.read_draft("linked").is_err());
    assert!(
        store
            .strengthen_draft("linked", source("a", "b"), &[], &[])
            .is_err()
    );
    assert!(!missing.exists());
    assert_eq!(fs::read_link(target).unwrap(), missing);
}

#[test]
fn concurrent_strengthening_keeps_every_new_session() {
    use std::sync::Barrier;
    use std::thread;

    let tmp = TestDir::new();
    let user_dir = tmp.0.join("skills");
    let store = DraftStore::new(user_dir.clone(), Some(Arc::new(|| 100)));
    store
        .write_draft(&skill_md("concurrent"), sidecar())
        .unwrap();
    let barrier = Barrier::new(12);
    thread::scope(|scope| {
        for n in 0..12 {
            let barrier = &barrier;
            let user_dir = user_dir.clone();
            scope.spawn(move || {
                let store = DraftStore::new(user_dir, Some(Arc::new(|| 100)));
                barrier.wait();
                store
                    .strengthen_draft(
                        "concurrent",
                        source(&format!("session-{n}"), "project"),
                        &[],
                        &[],
                    )
                    .unwrap();
            });
        }
    });
    let side = store.read_draft("concurrent").unwrap().side.unwrap();
    assert_eq!(side.recurrence, 13);
    let mut sessions: Vec<_> = side.sources.into_iter().map(|src| src.session_id).collect();
    sessions.sort();
    let mut expected: Vec<_> = (0..12).map(|n| format!("session-{n}")).collect();
    expected.sort();
    assert_eq!(sessions, expected);
}

#[cfg(unix)]
#[test]
fn draft_root_and_sidecar_links_cannot_redirect_store_operations() {
    use std::os::unix::fs::symlink;

    let tmp = TestDir::new();
    let user_dir = tmp.0.join("skills");
    fs::create_dir(&user_dir).unwrap();
    let foreign = tmp.0.join("foreign");
    fs::create_dir_all(foreign.join("draft")).unwrap();
    let foreign_md = foreign.join("draft/SKILL.md");
    fs::write(&foreign_md, b"foreign data").unwrap();

    let store = DraftStore::new(user_dir, Some(Arc::new(|| 100)));
    symlink(&foreign, store.drafts_dir()).unwrap();
    assert!(store.list_all_drafts().is_err());
    assert!(store.read_draft("draft").is_err());
    assert!(store.delete_draft("draft").is_err());
    assert!(store.gc_drafts(100, 1, 1).is_err());
    assert!(store.write_draft(&skill_md("new"), sidecar()).is_err());
    assert_eq!(fs::read(&foreign_md).unwrap(), b"foreign data");
    assert_eq!(fs::read_dir(&foreign).unwrap().count(), 1);

    fs::remove_file(store.drafts_dir()).unwrap();
    let draft = store.write_draft(&skill_md("draft"), sidecar()).unwrap();
    let sidecar = draft.join(".distill.json");
    let original = fs::read(&sidecar).unwrap();
    let foreign_sidecar = foreign.join("sidecar");
    fs::write(&foreign_sidecar, &original).unwrap();
    fs::remove_file(&sidecar).unwrap();
    symlink(&foreign_sidecar, &sidecar).unwrap();
    assert!(store.read_draft("draft").unwrap().side.is_none());
    assert!(matches!(
        store.strengthen_draft("draft", source("new", "project"), &[], &[]),
        Err(SkillMgrError::InvalidSidecar { path, .. }) if path == sidecar
    ));
    assert_eq!(fs::read(foreign_sidecar).unwrap(), original);
}

#[test]
fn write_draft_rejects_unknown_schema_version_without_disk_writes() {
    let tmp = TestDir::new();
    let user_dir = tmp.0.join("skills");
    let store = DraftStore::new(user_dir.clone(), Some(Arc::new(|| 50)));
    let side = DraftSidecar {
        schema_version: 2,
        ..sidecar()
    };

    let result = store.write_draft(&skill_md("bad-version"), side);
    assert!(matches!(result, Err(SkillMgrError::InvalidSidecar { .. })));
    assert!(!user_dir.exists());
    assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 0);
}
