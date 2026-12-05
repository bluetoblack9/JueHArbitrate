use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use arbitrate_core::paths::{Paths, canonical_project_root, normalize_canonical_path, project_id};
use arbitrate_state::memory::{Entry, ProjectMemory, resolve_memory_project_id};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

fn temp_dir() -> PathBuf {
    let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "arbitrate-project-identity-{}-{id}",
        std::process::id()
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn canonical_project_root_resolves_parent_components_and_symlinks() {
    let base = temp_dir();
    let real = base.join("real");
    fs::create_dir_all(real.join("child")).unwrap();

    #[cfg(unix)]
    {
        let alias = base.join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let got = canonical_project_root(&alias.join("child/..")).unwrap();
        assert_eq!(got, fs::canonicalize(&real).unwrap());
    }

    #[cfg(not(unix))]
    {
        let got = canonical_project_root(&real.join("child/..")).unwrap();
        assert_eq!(
            fs::canonicalize(&got).unwrap(),
            fs::canonicalize(&real).unwrap()
        );
    }
}

#[test]
fn normalize_canonical_path_removes_safe_verbatim_prefixes() {
    assert_eq!(
        normalize_canonical_path(Path::new(r"\\?\C:\work\repo")),
        PathBuf::from(r"C:\work\repo")
    );
    assert_eq!(
        normalize_canonical_path(Path::new(r"\\?\UNC\server\share\repo")),
        PathBuf::from(r"\\server\share\repo")
    );
    assert_eq!(
        normalize_canonical_path(Path::new(r"\\?\C:\work\repo.")),
        PathBuf::from(r"\\?\C:\work\repo.")
    );
}

#[cfg(windows)]
#[test]
fn canonical_project_root_normalizes_real_windows_directory() {
    let dir = temp_dir();
    let canonical = fs::canonicalize(&dir).unwrap();
    assert_eq!(
        canonical_project_root(&dir).unwrap(),
        normalize_canonical_path(&canonical)
    );
}

#[test]
fn memory_marker_is_exact_and_old_seek_directories_are_ignored() {
    let root = temp_dir();
    let paths = Paths::from_root(root.join("new-arbitrate-home"));
    fs::create_dir_all(paths.root().join("projects")).unwrap();
    fs::create_dir_all(root.join(".seek/projects")).unwrap();
    let project = root.join("workspace");
    fs::create_dir_all(&project).unwrap();
    let canonical = canonical_project_root(&project).unwrap();
    let legacy_memory = root
        .join(".seek/projects")
        .join(project_id(&canonical))
        .join("memory");
    fs::create_dir_all(&legacy_memory).unwrap();
    fs::write(
        legacy_memory.join("manifest.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "project_id": project_id(&canonical),
            "abs_path": canonical.to_string_lossy(),
            "created_at": 1,
            "updated_at": 1,
        }))
        .unwrap(),
    )
    .unwrap();

    assert!(
        ProjectMemory::load_read_only(&paths, &canonical)
            .unwrap()
            .is_none()
    );
    let memory = ProjectMemory::load_or_create(&paths, &canonical, 100).unwrap();
    let marker = fs::read(canonical.join(".arbitrate/project-id")).unwrap();
    assert_eq!(marker.len(), 17);
    assert_eq!(marker[16], b'\n');
    assert_eq!(resolve_memory_project_id(&canonical), memory.id());
    assert!(
        marker[..16]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    );
    assert!(!paths.projects().join("stale-seek-id").exists());
}

#[test]
fn moved_project_keeps_memory_identity_and_reanchors_path_namespaces() {
    let root = temp_dir();
    let paths = Paths::from_root(root.join("state"));
    let original = root.join("project-before-move");
    fs::create_dir_all(&original).unwrap();
    let old_root = canonical_project_root(&original).unwrap();
    let old_pid = project_id(&old_root);
    let memory = ProjectMemory::load_or_create(&paths, &old_root, 10).unwrap();
    let memory_id = memory.id().to_owned();
    memory
        .add(Entry::new("move-note", "kept", "memory follows marker"), 11)
        .unwrap();
    let old_memory_dir = memory.memory_dir().to_path_buf();
    let old_assets = paths.project_assets(&old_root);
    let old_plans = paths.project_plans(&old_root);
    let old_checkpoints = paths.session_checkpoint_dir(&old_root, "sid").unwrap();
    let old_subagents = paths.subagents_index(&old_root);

    let moved = root.join("project-after-move");
    fs::rename(&original, &moved).unwrap();
    let new_root = canonical_project_root(&moved).unwrap();
    let new_pid = project_id(&new_root);
    assert_ne!(old_pid, new_pid);

    let moved_memory = ProjectMemory::load_or_create(&paths, &new_root, 20).unwrap();
    assert_eq!(moved_memory.id(), memory_id);
    assert_eq!(moved_memory.abs_path(), new_root.to_string_lossy());
    assert_eq!(
        moved_memory.get("move-note").unwrap().content,
        "memory follows marker"
    );
    assert_eq!(moved_memory.memory_dir(), old_memory_dir);
    assert_ne!(paths.project_assets(&new_root), old_assets);
    assert_ne!(paths.project_plans(&new_root), old_plans);
    assert_ne!(
        paths.session_checkpoint_dir(&new_root, "sid").unwrap(),
        old_checkpoints
    );
    assert_ne!(paths.subagents_index(&new_root), old_subagents);
    assert_eq!(
        paths.project_assets(&new_root),
        paths.projects().join(&new_pid).join("assets")
    );
}
