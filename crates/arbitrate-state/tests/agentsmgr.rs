use std::path::{Path, PathBuf};
use std::sync::{
    Barrier,
    atomic::{AtomicUsize, Ordering},
};

use arbitrate_core::{agenttypes, paths::Paths};
use arbitrate_state::agentsmgr::{CreateOptions, Scope, create, remove};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn create_round_trips_all_fields_in_the_published_file() {
    let project = TempDir::new("agents-manager-project");
    let home = TempDir::new("agents-manager-home");
    let paths = Paths::from_root(home.path());
    let result = create(
        project.path(),
        Some(&paths),
        &CreateOptions {
            name: "verify",
            description: "[check]\r\n\twith \"quotes\"",
            body: "Audit the fixture.",
            tools: &["read", "grep"],
            provider: "glm",
            model: "glm-5.3",
            effort: "high",
            workflow: "plan-analyze",
            max_turns: 12,
            scope: Scope::Project,
        },
    )
    .unwrap();
    assert!(result.path.is_absolute());
    assert_eq!(result.name, "verify");
    let bytes = std::fs::read(&result.path).unwrap();
    let expected = concat!(
        "---\nname: verify\ndescription: \"[check]   with \"quotes\"\"\n",
        "tools: [read, grep]\nprovider: glm\nmodel: glm-5.3\neffort: high\n",
        "workflow: plan-analyze\nmax_turns: 12\n---\n\nAudit the fixture.\n"
    );
    assert_eq!(bytes, expected.as_bytes());
    let (set, stats) = agenttypes::load_for_project(project.path(), Some(&paths), None);
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    let definition = set.get("verify").unwrap();
    assert_eq!(definition.description, "[check]   with \"quotes\"");
    assert_eq!(definition.tools, ["read", "grep"]);
    assert_eq!(definition.max_turns, 12);
}

#[test]
fn invalid_create_inputs_leave_the_scope_absent() {
    let project = TempDir::new("agents-manager-validate");
    let home = TempDir::new("agents-manager-home-absent");
    let paths = Paths::from_root(home.path().join("absent"));
    for invalid in [
        CreateOptions {
            name: "bad\nname: valid",
            description: "d",
            ..Default::default()
        },
        CreateOptions {
            name: "valid",
            description: " ",
            ..Default::default()
        },
        CreateOptions {
            name: "valid",
            description: "d",
            provider: "glm\nworkflow: plan-analyze",
            ..Default::default()
        },
        CreateOptions {
            name: "valid",
            description: "d",
            tools: &["ask_user"],
            ..Default::default()
        },
    ] {
        assert!(create(project.path(), Some(&paths), &invalid).is_err());
        assert!(!paths.root().exists());
    }
}

#[test]
fn concurrent_create_publishes_exactly_one_complete_file() {
    let project = TempDir::new("agents-manager-concurrent-project");
    let home = TempDir::new("agents-manager-concurrent-home");
    let paths = Paths::from_root(home.path());
    let barrier = Barrier::new(8);
    std::thread::scope(|threads| {
        let threads = (0..8)
            .map(|_| {
                threads.spawn(|| {
                    barrier.wait();
                    create(
                        project.path(),
                        Some(&paths),
                        &CreateOptions {
                            name: "review",
                            description: "review code",
                            ..Default::default()
                        },
                    )
                })
            })
            .collect::<Vec<_>>();
        let results = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    });
    let directory = paths.user_agents();
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
    let contents = std::fs::read_to_string(directory.join("review.md")).unwrap();
    assert!(contents.contains("You are a review subagent."));
    assert!(contents.contains("TODO"));
    assert!(contents.ends_with('\n'));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(directory.join("review.md"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[test]
fn deleting_builtin_and_project_aliases_preserves_the_project_file() {
    let project = TempDir::new("agents-manager-alias-project");
    let home = TempDir::new("agents-manager-alias-home");
    let paths = Paths::from_root(home.path());
    let builtins = agenttypes::load_for_project(project.path(), Some(&paths), None).0;
    assert!(
        remove(project.path(), Some(&paths), &builtins, "explore")
            .unwrap_err()
            .to_string()
            .contains("built-in")
    );
    let alias_paths = Paths::from_root(project.path().join(".arbitrate"));
    let project_file = create(
        project.path(),
        None,
        &CreateOptions {
            name: "explore",
            description: "project role",
            scope: Scope::Project,
            ..Default::default()
        },
    )
    .unwrap()
    .path;
    let bytes = std::fs::read(&project_file).unwrap();
    let set = agenttypes::load_for_project(project.path(), Some(&alias_paths), None).0;
    assert!(remove(project.path(), Some(&alias_paths), &set, "explore").is_err());
    assert!(
        create(
            project.path(),
            Some(&alias_paths),
            &CreateOptions {
                name: "different",
                description: "user role",
                ..Default::default()
            }
        )
        .is_err()
    );
    assert_eq!(std::fs::read(project_file).unwrap(), bytes);
    assert!(!alias_paths.user_agents().join("different.md").exists());
}

#[cfg(unix)]
#[test]
fn user_removal_unlinks_the_entry_and_never_follows_its_target() {
    use std::os::unix::fs::symlink;

    let project = TempDir::new("agents-manager-links-project");
    let home = TempDir::new("agents-manager-links-home");
    let paths = Paths::from_root(home.path());
    let external = project.path().join("external.md");
    std::fs::write(&external, "outside content").unwrap();
    std::fs::create_dir(paths.user_agents()).unwrap();
    symlink(&external, paths.user_agents().join("link.md")).unwrap();
    symlink(Path::new("missing"), paths.user_agents().join("stale.md")).unwrap();
    std::fs::create_dir(paths.user_agents().join("folder.md")).unwrap();
    let set = agenttypes::load_for_project(project.path(), Some(&paths), None).0;
    assert!(
        create(
            project.path(),
            Some(&paths),
            &CreateOptions {
                name: "stale",
                description: "d",
                ..Default::default()
            }
        )
        .is_err()
    );
    for name in ["link", "stale"] {
        remove(project.path(), Some(&paths), &set, name).unwrap();
        assert!(std::fs::symlink_metadata(paths.user_agents().join(format!("{name}.md"))).is_err());
    }
    assert!(remove(project.path(), Some(&paths), &set, "folder").is_err());
    assert!(paths.user_agents().join("folder.md").is_dir());
    assert_eq!(
        std::fs::read_to_string(external).unwrap(),
        "outside content"
    );
}

#[test]
fn remove_deletes_user_override_of_builtin_and_restores_builtin() {
    let project = TempDir::new("agents-manager-user-override-project");
    let home = TempDir::new("agents-manager-user-override-home");
    let paths = Paths::from_root(home.path());
    let created = create(
        project.path(),
        Some(&paths),
        &CreateOptions {
            name: "explore",
            description: "user explore override",
            scope: Scope::User,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(created.path.exists());

    let set = agenttypes::load_for_project(project.path(), Some(&paths), None).0;
    assert_eq!(set.get("explore").unwrap().origin, agenttypes::Origin::User);

    let removed = remove(project.path(), Some(&paths), &set, "explore").unwrap();
    assert_eq!(removed.name, "explore");
    assert_eq!(removed.path, created.path);
    assert!(!created.path.exists());

    let reloaded = agenttypes::load_for_project(project.path(), Some(&paths), None).0;
    assert_eq!(
        reloaded.get("explore").unwrap().origin,
        agenttypes::Origin::Builtin
    );
}

#[test]
fn remove_missing_and_project_only_definitions_report_git_hint() {
    let project = TempDir::new("agents-manager-git-hint-project");
    let home = TempDir::new("agents-manager-git-hint-home");
    let paths = Paths::from_root(home.path());
    let project_file = create(
        project.path(),
        Some(&paths),
        &CreateOptions {
            name: "team-only",
            description: "checked in role",
            scope: Scope::Project,
            ..Default::default()
        },
    )
    .unwrap()
    .path;
    let project_bytes = std::fs::read(&project_file).unwrap();

    let set = agenttypes::load_for_project(project.path(), Some(&paths), None).0;
    assert_eq!(
        set.get("team-only").unwrap().origin,
        agenttypes::Origin::Project
    );

    for name in ["missing-user-type", "team-only"] {
        let err = remove(project.path(), Some(&paths), &set, name).unwrap_err();
        assert!(
            err.to_string()
                .contains("project-level agent types are checked in"),
            "{name}: {err}"
        );
    }
    assert_eq!(std::fs::read(&project_file).unwrap(), project_bytes);
}

#[test]
fn user_scope_without_paths_returns_home_unavailable_error() {
    let project = TempDir::new("agents-manager-no-paths-project");
    let set = agenttypes::load_for_project(project.path(), None, None).0;
    let create_err = create(
        project.path(),
        None,
        &CreateOptions {
            name: "user-role",
            description: "d",
            scope: Scope::User,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        create_err.to_string().contains("home dir unavailable"),
        "{create_err}"
    );
    let remove_err = remove(project.path(), None, &set, "user-role").unwrap_err();
    assert!(
        remove_err.to_string().contains("home dir unavailable"),
        "{remove_err}"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_scope_directories_are_rejected_by_create_and_remove() {
    use std::os::unix::fs::symlink;

    let project = TempDir::new("agents-manager-symlink-scope-project");
    let home = TempDir::new("agents-manager-symlink-scope-home");
    let paths = Paths::from_root(home.path());

    // 1. Symlinked user agents/ directory.
    let target_user = TempDir::new("agents-manager-symlink-user-target");
    std::fs::write(
        target_user.path().join("keep.md"),
        "---\ndescription: keep\n---\nRole.\n",
    )
    .unwrap();
    symlink(target_user.path(), paths.user_agents()).unwrap();

    let mut set = agenttypes::Set::default();
    set.add(agenttypes::Definition {
        name: "keep".into(),
        origin: agenttypes::Origin::User,
        ..Default::default()
    });
    assert!(
        create(
            project.path(),
            Some(&paths),
            &CreateOptions {
                name: "new-user",
                description: "d",
                scope: Scope::User,
                ..Default::default()
            },
        )
        .is_err()
    );
    assert!(remove(project.path(), Some(&paths), &set, "keep").is_err());
    assert!(target_user.path().join("keep.md").exists());
    assert!(!target_user.path().join("new-user.md").exists());

    // 2. Symlinked project .arbitrate/agents/ directory.
    let target_project = TempDir::new("agents-manager-symlink-project-target");
    let project_root_dir = project.path().join(".arbitrate");
    std::fs::create_dir_all(&project_root_dir).unwrap();
    symlink(target_project.path(), project_root_dir.join("agents")).unwrap();
    assert!(
        create(
            project.path(),
            Some(&paths),
            &CreateOptions {
                name: "proj-role",
                description: "d",
                scope: Scope::Project,
                ..Default::default()
            },
        )
        .is_err()
    );
    assert!(!target_project.path().join("proj-role.md").exists());
}

#[test]
fn invalid_tools_punctuation_and_invalid_project_inputs_make_zero_writes() {
    let project = TempDir::new("agents-manager-zero-write-project");
    let home = TempDir::new("agents-manager-zero-write-home");
    let paths = Paths::from_root(home.path().join("absent"));

    for bad_tool in ["read,grep", "read]"] {
        let err = create(
            project.path(),
            Some(&paths),
            &CreateOptions {
                name: "valid",
                description: "d",
                tools: &[bad_tool],
                scope: Scope::User,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("',' or ']'"), "{bad_tool}: {err}");
        assert!(!paths.root().exists());
    }

    for invalid in [
        CreateOptions {
            name: "Invalid_Name",
            description: "d",
            scope: Scope::Project,
            ..Default::default()
        },
        CreateOptions {
            name: "valid",
            description: " ",
            scope: Scope::Project,
            ..Default::default()
        },
        CreateOptions {
            name: "valid",
            description: "d",
            tools: &["read,grep"],
            scope: Scope::Project,
            ..Default::default()
        },
        CreateOptions {
            name: "valid",
            description: "d",
            tools: &["read]"],
            scope: Scope::Project,
            ..Default::default()
        },
        CreateOptions {
            name: "valid",
            description: "d",
            effort: "turbo",
            scope: Scope::Project,
            ..Default::default()
        },
    ] {
        assert!(create(project.path(), Some(&paths), &invalid).is_err());
        assert!(!project.path().join(".arbitrate").exists());
    }
}
