use arbitrate_core::paths::Paths;
use arbitrate_tools::{
    cancel::CancelSource,
    worktree::{Cleanup, Manager},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn git(path: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@local",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .current_dir(path)
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}
struct Repo {
    root: PathBuf,
    project: PathBuf,
    paths: Paths,
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Repo {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "arbitrate-wt-{:x}",
            u64::from_be_bytes(arbitrate_state::atomic::random_bytes_8().unwrap())
        ));
        let project = root.join("project 空");
        fs::create_dir_all(&project).unwrap();
        git(&project, &["init", "-b", "main"]);
        fs::write(project.join("a"), "first").unwrap();
        git(&project, &["add", "a"]);
        git(&project, &["commit", "-m", "first"]);
        let paths = Paths::from_root(root.join("home dir"));
        Self {
            root,
            project,
            paths,
        }
    }
    fn manager(&self) -> Manager {
        Manager::new(&self.paths, &self.project).unwrap()
    }
}
#[tokio::test]
async fn create_map_status_keep_restart_and_clean() {
    let repo = Repo::new();
    let mgr = repo.manager();
    let (_, c) = CancelSource::new();
    assert!(mgr.list_from_disk(&c).await.unwrap().is_empty());
    assert!(!repo.paths.root().exists());
    assert!(mgr.create("", "missing", &c).await.is_err());
    let wt = mgr.create("feature/demo", "HEAD", &c).await.unwrap();
    assert_eq!(wt.branch, "feature/demo");
    assert_eq!(wt.base, git(&repo.project, &["rev-parse", "HEAD"]));
    assert_eq!(mgr.list().len(), 1);
    assert_eq!(
        mgr.map_to_project(&wt.path.join("a")),
        arbitrate_core::paths::canonical_project_root(&repo.project)
            .unwrap()
            .join("a")
    );
    assert_eq!(mgr.status(&wt.path, &c).await.unwrap(), 0);
    assert!(mgr.cleanup(&repo.project, "discard", &c).await.is_err());
    assert!(mgr.cleanup(&wt.path, "bad", &c).await.is_err());
    assert!(repo.manager().cleanup(&wt.path, "", &c).await.is_err());
    fs::write(wt.path.join("a"), "modified").unwrap();
    assert!(matches!(
        mgr.cleanup(&wt.path, "", &c).await.unwrap(),
        Cleanup::Kept { changes: 1, .. }
    ));
    assert_eq!(mgr.map_to_project(&wt.path), wt.path);
    let restart = repo.manager();
    assert_eq!(restart.list_from_disk(&c).await.unwrap(), [wt.clone()]);
    git(&wt.path, &["restore", "a"]);
    assert!(matches!(
        restart.cleanup(&wt.path, "discard", &c).await.unwrap(),
        Cleanup::Cleaned
    ));
    assert!(!wt.path.exists());
    assert_eq!(git(&repo.project, &["rev-parse", "feature/demo"]), wt.base);
}
#[tokio::test]
async fn discard_restores_staged_working_and_untracked_bytes() {
    let repo = Repo::new();
    let mgr = repo.manager();
    let (_, c) = CancelSource::new();
    for mixed in [true, false] {
        let wt = mgr.create("", "", &c).await.unwrap();
        if mixed {
            fs::write(wt.path.join("a"), "staged").unwrap();
            git(&wt.path, &["add", "a"]);
            fs::write(wt.path.join("a"), "working").unwrap();
        }
        fs::write(wt.path.join("binary"), [0, 255, 1]).unwrap();
        let Cleanup::Discarded { rescue, .. } = mgr.cleanup(&wt.path, "discard", &c).await.unwrap()
        else {
            panic!()
        };
        assert!(!wt.path.exists());
        let restore = repo.root.join(format!("restore-{mixed}"));
        git(
            &repo.project,
            &[
                "worktree",
                "add",
                "--detach",
                restore.to_str().unwrap(),
                "HEAD",
            ],
        );
        git(&restore, &["stash", "apply", "--index", &rescue]);
        assert_eq!(fs::read(restore.join("binary")).unwrap(), [0, 255, 1]);
        if mixed {
            assert_eq!(git(&restore, &["show", ":a"]), "staged");
            assert_eq!(fs::read(restore.join("a")).unwrap(), b"working");
        }
        assert_eq!(fs::read(repo.project.join("a")).unwrap(), b"first");
    }
    assert_eq!(mgr.prune_discarded(0, &c).await.unwrap(), 2);
}
#[tokio::test]
async fn gc_protects_leased_dirty_and_unmerged_tips() {
    let repo = Repo::new();
    let mgr = repo.manager();
    let (_, c) = CancelSource::new();
    let (one, two) = tokio::join!(mgr.create("", "", &c), mgr.create("", "", &c));
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_ne!(one.id, two.id);
    fs::write(two.path.join("a"), "new").unwrap();
    git(&two.path, &["commit", "-am", "new"]);
    let gc = repo.manager();
    assert_eq!(gc.prune_orphans(1, &c).await.unwrap(), 0);
    drop(mgr);
    assert_eq!(gc.prune_orphans(1, &c).await.unwrap(), 1);
    assert!(!one.path.exists());
    assert!(two.path.exists());
    assert!(!git(&repo.project, &["branch", "--list"]).contains(&one.branch));
    git(&repo.project, &["merge", "--ff-only", &two.branch]);
    fs::write(two.path.join("b"), "dirty").unwrap();
    assert_eq!(gc.prune_orphans(1, &c).await.unwrap(), 0);
    fs::remove_file(two.path.join("b")).unwrap();
    assert_eq!(gc.prune_orphans(1, &c).await.unwrap(), 1);
}

#[tokio::test]
async fn gc_only_removes_owned_stale_metadata_and_preserves_custom_branches() {
    let repo = Repo::new();
    let mgr = repo.manager();
    let (_, c) = CancelSource::new();
    let wt = mgr.create("keep-me", "", &c).await.unwrap();
    let external = repo.root.join("external");
    git(
        &repo.project,
        &[
            "worktree",
            "add",
            "--detach",
            external.to_str().unwrap(),
            "HEAD",
        ],
    );
    fs::remove_dir_all(&external).unwrap();
    fs::remove_dir_all(&wt.path).unwrap();
    drop(mgr);
    let gc = repo.manager();
    assert_eq!(
        gc.prune_orphans(1, &c).await.unwrap(),
        1,
        "{:?}",
        gc.take_warnings()
    );
    assert_eq!(git(&repo.project, &["rev-parse", "keep-me"]), wt.base);
    let list = git(&repo.project, &["worktree", "list", "--porcelain"]);
    assert!(list.contains("external"));
    assert!(!list.contains(&wt.id));
}

#[tokio::test]
async fn gc_never_adopts_locked_missing_proof_or_legacy_trees() {
    let repo = Repo::new();
    let mgr = repo.manager();
    let (_, c) = CancelSource::new();
    for bad in [
        "-x",
        "refs/seek/worktrees/foo",
        "seek/wt/old",
        "arbitrate/wt/evil",
    ] {
        assert!(mgr.create(bad, "", &c).await.is_err());
    }
    let wt = mgr.create("", "", &c).await.unwrap();
    let locked = mgr.create("", "", &c).await.unwrap();
    git(
        &repo.project,
        &["worktree", "lock", locked.path.to_str().unwrap()],
    );
    drop(mgr);
    let gc = repo.manager();
    let metadata = wt
        .path
        .parent()
        .unwrap()
        .join(".management")
        .join(format!("{}.json", wt.id));
    fs::write(metadata, b"{}").unwrap();
    for r in [
        "refs/seek/worktrees/20000101-000000-abcdef",
        "refs/seek/discarded/20000101-000000",
        "refs/arbitrate/worktrees/bogus",
        "refs/arbitrate/discarded/20250229-000000-0000000000000000",
        "refs/arbitrate/discarded/notatime",
        "refs/heads/seek/wt/old",
    ] {
        git(&repo.project, &["update-ref", r, "HEAD"]);
    }
    let before = git(&repo.project, &["show-ref"]);
    assert!(gc.cleanup(&wt.path, "discard", &c).await.is_err());
    assert_eq!(gc.prune_orphans(1, &c).await.unwrap(), 0);
    assert_eq!(gc.prune_discarded(0, &c).await.unwrap(), 0);
    assert_eq!(before, git(&repo.project, &["show-ref"]));
    assert!(wt.path.is_dir() && locked.path.is_dir());
}

#[cfg(unix)]
#[tokio::test]
async fn aliased_home_uses_real_paths_but_rejects_replaced_leaf() {
    use std::os::unix::fs::symlink;
    let repo = Repo::new();
    let (_, c) = CancelSource::new();
    fs::create_dir(repo.paths.root()).unwrap();
    let alias = repo.root.join("link");
    symlink(repo.paths.root(), &alias).unwrap();
    let mgr = Manager::new(&Paths::from_root(&alias), &repo.project.join(".")).unwrap();
    let wt = mgr.create("", "", &c).await.unwrap();
    assert_eq!(mgr.list_from_disk(&c).await.unwrap(), [wt.clone()]);
    let backup = wt.path.with_file_name("backup");
    fs::rename(&wt.path, &backup).unwrap();
    symlink(&repo.project, &wt.path).unwrap();
    assert!(mgr.cleanup(&wt.path, "discard", &c).await.is_err());
    assert!(repo.project.join("a").exists());
}

#[tokio::test]
async fn other_process_cannot_collect_a_live_lease() {
    const MARKER: &str = "ARBITRATE_WT_LEASE_CHILD";
    if let Some(root) = std::env::var_os(MARKER) {
        let root = PathBuf::from(root);
        let manager = Manager::new(
            &Paths::from_root(root.join("home dir")),
            &root.join("project 空"),
        )
        .unwrap();
        let (_, c) = CancelSource::new();
        let wt = manager.list_from_disk(&c).await.unwrap().pop().unwrap();
        assert_eq!(manager.prune_orphans(1, &c).await.unwrap(), 0);
        assert!(manager.cleanup(&wt.path, "", &c).await.is_err());
        return;
    }
    let repo = Repo::new();
    let mgr = repo.manager();
    let (_, c) = CancelSource::new();
    let wt = mgr.create("", "", &c).await.unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "other_process_cannot_collect_a_live_lease"])
        .env(MARKER, &repo.root)
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stdout)
    );
    assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    assert!(wt.path.exists());
}

#[tokio::test]
async fn concurrent_rescues_leave_stash_and_parent_index_untouched() {
    let repo = Repo::new();
    let mgr = repo.manager();
    let (_, c) = CancelSource::new();
    fs::write(repo.project.join("a"), "parent").unwrap();
    git(&repo.project, &["stash", "push", "-m", "existing"]);
    let stash = git(&repo.project, &["rev-parse", "refs/stash"]);
    let one = mgr.create("", "", &c).await.unwrap();
    let two = mgr.create("", "", &c).await.unwrap();
    for wt in [&one, &two] {
        fs::remove_file(wt.path.join("a")).unwrap();
        fs::write(wt.path.join("extra"), &wt.id).unwrap();
    }
    let (a, b) = tokio::join!(
        mgr.cleanup(&one.path, "discard", &c),
        mgr.cleanup(&two.path, "discard", &c)
    );
    let Cleanup::Discarded { rescue: a, .. } = a.unwrap() else {
        panic!()
    };
    let Cleanup::Discarded { rescue: b, .. } = b.unwrap() else {
        panic!()
    };
    assert_ne!(a, b);
    assert_eq!(
        git(&repo.project, &["show", &format!("{a}^3:extra")]),
        one.id
    );
    assert_eq!(
        git(&repo.project, &["show", &format!("{b}^3:extra")]),
        two.id
    );
    assert_eq!(git(&repo.project, &["rev-parse", "refs/stash"]), stash);
    assert_eq!(git(&repo.project, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn symbolic_rescue_is_never_followed_and_does_not_block_valid_siblings() {
    let repo = Repo::new();
    let mgr = repo.manager();
    let (_, c) = CancelSource::new();
    let bogus = "refs/arbitrate/discarded/20000101-000000-0000000000000001";
    let valid = "refs/arbitrate/discarded/20000101-000000-0000000000000002";
    git(&repo.project, &["symbolic-ref", bogus, "refs/heads/main"]);
    git(&repo.project, &["update-ref", valid, "HEAD"]);
    assert_eq!(mgr.prune_discarded(0, &c).await.unwrap(), 1);
    assert_eq!(
        git(&repo.project, &["symbolic-ref", bogus]),
        "refs/heads/main"
    );
    assert_eq!(
        git(&repo.project, &["rev-parse", bogus]),
        git(&repo.project, &["rev-parse", "HEAD"])
    );
}

#[tokio::test]
async fn symbolic_worktree_pin_is_skipped_without_aborting_orphan_gc() {
    let repo = Repo::new();
    let (_, c) = CancelSource::new();
    let wt = repo.manager().create("", "", &c).await.unwrap();
    let bogus = "refs/arbitrate/worktrees/20000101-000000-000001";
    git(&repo.project, &["symbolic-ref", bogus, "refs/heads/main"]);

    let mgr = repo.manager();
    assert_eq!(mgr.prune_orphans(1, &c).await.unwrap(), 1);
    assert!(!wt.path.exists());
    assert_eq!(
        git(&repo.project, &["symbolic-ref", bogus]),
        "refs/heads/main"
    );
}

#[tokio::test]
async fn stale_metadata_cleanup_ignores_corrupt_unrelated_sibling_admin_dir() {
    let repo = Repo::new();
    let (_, c) = CancelSource::new();
    let wt = repo.manager().create("", "", &c).await.unwrap();
    let common = PathBuf::from(git(
        &repo.project,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ));
    let corrupt = common.join("worktrees").join("unrelated-corrupt");
    fs::create_dir_all(&corrupt).unwrap();
    fs::write(corrupt.join("gitdir"), "").unwrap();

    fs::remove_dir_all(&wt.path).unwrap();
    let mgr = repo.manager();
    assert_eq!(mgr.prune_orphans(1, &c).await.unwrap(), 1);
    assert!(corrupt.is_dir());
    assert!(mgr.list_from_disk(&c).await.unwrap().is_empty());
}

#[tokio::test]
async fn reserved_branch_prefixes_and_head_are_rejected_while_head_base_works() {
    let repo = Repo::new();
    let mgr = repo.manager();
    let (_, c) = CancelSource::new();
    for bad in [
        "arbitrate",
        "arbitrate/wt",
        "arbitrate/wt/manual",
        "seek",
        "seek/wt",
        "seek/wt/manual",
        "HEAD",
        "head",
        "refs/heads/topic",
        "-flag",
    ] {
        assert!(
            mgr.create(bad, "", &c).await.is_err(),
            "expected reserved/invalid branch {bad:?} to fail"
        );
    }
    let ok = mgr.create("valid-topic", "HEAD", &c).await.unwrap();
    assert_eq!(ok.branch, "valid-topic");
    assert_eq!(
        mgr.cleanup(&ok.path, "keep", &c).await.unwrap(),
        Cleanup::Cleaned
    );
}

#[tokio::test]
async fn dirty_submodule_is_reported_by_status_and_kept_by_cleanup() {
    let repo = Repo::new();
    let sub = repo.root.join("subrepo");
    fs::create_dir_all(&sub).unwrap();
    git(&sub, &["init", "-b", "main"]);
    fs::write(sub.join("lib.txt"), "v1\n").unwrap();
    git(&sub, &["add", "lib.txt"]);
    git(&sub, &["commit", "-m", "sub"]);

    git(
        &repo.project,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            sub.to_str().unwrap(),
            "deps/sub",
        ],
    );
    git(&repo.project, &["commit", "-m", "add submodule"]);

    let mgr = repo.manager();
    let (_, c) = CancelSource::new();
    let wt = mgr.create("", "", &c).await.unwrap();
    git(
        &wt.path,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
        ],
    );
    fs::write(wt.path.join("deps/sub/lib.txt"), "dirty\n").unwrap();
    assert!(mgr.status(&wt.path, &c).await.unwrap() > 0);
    assert!(matches!(
        mgr.cleanup(&wt.path, "keep", &c).await.unwrap(),
        Cleanup::Kept { changes, .. } if changes > 0
    ));
    assert!(wt.path.exists());
}

#[tokio::test]
async fn two_projects_sharing_one_git_repo_isolate_orphan_gc() {
    let repo = Repo::new();
    let project_a = repo.project.join("pkg-a");
    let project_b = repo.project.join("pkg-b");
    fs::create_dir_all(&project_a).unwrap();
    fs::create_dir_all(&project_b).unwrap();
    let (_, c) = CancelSource::new();

    let wt_a = Manager::new(&repo.paths, &project_a)
        .unwrap()
        .create("", "", &c)
        .await
        .unwrap();
    let wt_b = Manager::new(&repo.paths, &project_b)
        .unwrap()
        .create("", "", &c)
        .await
        .unwrap();

    let gc_a = Manager::new(&repo.paths, &project_a).unwrap();
    assert_eq!(gc_a.prune_orphans(1, &c).await.unwrap(), 1);
    assert!(!wt_a.path.exists());
    assert!(wt_b.path.exists());

    let gc_b = Manager::new(&repo.paths, &project_b).unwrap();
    assert_eq!(gc_b.list_from_disk(&c).await.unwrap().len(), 1);
    assert_eq!(gc_b.prune_orphans(1, &c).await.unwrap(), 1);
    assert!(!wt_b.path.exists());
}

#[tokio::test]
async fn submodule_external_filters_are_rejected_before_direct_and_nested_status() {
    let repo = Repo::new();
    let leaf = repo.root.join("filter-source");
    fs::create_dir_all(&leaf).unwrap();
    git(&leaf, &["init", "-b", "main"]);
    fs::write(leaf.join("lib.txt"), "original\n").unwrap();
    fs::write(leaf.join(".gitattributes"), "lib.txt filter=probe\n").unwrap();
    git(&leaf, &["add", ".gitattributes", "lib.txt"]);
    git(&leaf, &["commit", "-m", "sub"]);

    let add_submodule = |parent: &Path, source: &Path, path: &str| {
        git(
            parent,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                source.to_str().unwrap(),
                path,
            ],
        );
        git(parent, &["commit", "-m", "add submodule"]);
    };
    let intermediate = repo.root.join("intermediate-source");
    fs::create_dir_all(&intermediate).unwrap();
    git(&intermediate, &["init", "-b", "main"]);
    add_submodule(&intermediate, &leaf, "nested");
    add_submodule(&repo.project, &intermediate, "deps/intermediate");
    add_submodule(&repo.project, &leaf, "deps/direct");

    let mgr = repo.manager();
    let (_, cancel) = CancelSource::new();
    let tree = mgr.create("", "", &cancel).await.unwrap();
    git(
        &tree.path,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--recursive",
        ],
    );
    for path in ["deps/direct", "deps/intermediate/nested"] {
        let module = tree.path.join(path);
        git(
            &module,
            &[
                "config",
                "filter.probe.clean",
                "echo executed > filter-ran && cat",
            ],
        );
        fs::write(module.join("lib.txt"), "modified\n").unwrap();
        let result = mgr.status(&tree.path, &cancel).await;
        assert!(
            !module.join("filter-ran").exists(),
            "the filter executed in {path}"
        );
        assert!(result.unwrap_err().contains("external content filter"));
        git(&module, &["config", "--unset", "filter.probe.clean"]);
    }
}
