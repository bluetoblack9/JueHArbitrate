use super::git::{Git, GitFuture, GitRunner, RefTransaction};
use super::rescue::tests::{Fixture, fixture};
use super::{Cleanup, Manager, pin};
use crate::{
    cancel::{CancelSignal, CancelSource, ExecContext},
    permission::{Policy, Preference},
    tools::worktree::IsolationWorktree,
};
use arbitrate_core::paths::Paths;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::Notify;

const OWNED: &str = "refs/arbitrate/worktrees/";
const RESCUES: &str = "refs/arbitrate/discarded/";

enum Scenario {
    CancelBeforeAutopilotCommit(Arc<CancelSource>),
    CancelAfterAutopilotCommit(Arc<CancelSource>),
    FailAutopilotCommit,
    FailAutopilotStat,
    FailPinCreate,
    CancelOnPinCreate(Arc<CancelSource>),
    RaceCheckoutBeforeAdd,
    RaceBranchBeforeAdd {
        repo: PathBuf,
        branch: String,
    },
    FailDiscardEnum,
    ForbidGit,
    FailPinDelete,
    FailRescuePublish,
    AddFileAfterReset,
    CheckoutAfterPrepare {
        external: Fixture,
        branch: String,
    },
    PauseRescue {
        prepared: Arc<Notify>,
        release: Arc<Notify>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Update<'a> {
    Create(&'a str),
    Delete(&'a str),
    Other,
}

fn update(args: &[OsString]) -> Update<'_> {
    let [operation, mode, name, target, ..] = args else {
        return Update::Other;
    };
    if operation != "update-ref" || mode != "--no-deref" {
        return Update::Other;
    }
    if name == "-d" {
        return target.to_str().map_or(Update::Other, Update::Delete);
    }
    name.to_str().map_or(Update::Other, Update::Create)
}

impl GitRunner for Scenario {
    fn run<'a>(
        &'a self,
        cwd: &'a Path,
        args: &'a [OsString],
        index: Option<&'a Path>,
        stdin: &'a [u8],
        cancel: &'a CancelSignal,
    ) -> GitFuture<'a, Output> {
        Box::pin(async move {
            if matches!(self, Self::ForbidGit) {
                return Err(format!("unexpected git call: {args:?}"));
            }
            if matches!(self, Self::RaceCheckoutBeforeAdd)
                && args.starts_with(&[OsString::from("worktree"), OsString::from("add")])
            {
                // Another process wins the exact path, branch and base before our add.
                let raced = Git.run(cwd, args, index, stdin, cancel).await?;
                assert!(raced.status.success());
            }
            if let Self::RaceBranchBeforeAdd { repo, branch } = self
                && args.starts_with(&[OsString::from("worktree"), OsString::from("add")])
            {
                let out = Git
                    .run(
                        repo,
                        &[OsString::from("branch"), OsString::from(branch)],
                        None,
                        b"",
                        cancel,
                    )
                    .await?;
                assert!(out.status.success());
            }
            if matches!(self, Self::FailDiscardEnum)
                && args.first().is_some_and(|a| a == "for-each-ref")
                && args.last().is_some_and(|a| a == RESCUES)
            {
                return Err("injected discarded enumeration failure".into());
            }
            if let (Self::CancelOnPinCreate(source), Update::Create(reference)) =
                (self, update(args))
                && reference.starts_with(OWNED)
            {
                source.cancel();
                return Err("git update-ref: cancelled".into());
            }
            let fail = match (self, update(args)) {
                (Self::FailPinCreate, Update::Create(reference))
                | (Self::FailPinDelete, Update::Delete(reference)) => reference.starts_with(OWNED),
                (Self::FailRescuePublish, Update::Create(reference)) => {
                    reference.starts_with(RESCUES)
                }
                _ => false,
            };
            if fail {
                return Err("injected Git reference failure".into());
            }
            let command = args.first().and_then(|arg| arg.to_str());
            if matches!(self, Self::FailAutopilotCommit) && command == Some("commit") {
                return Err("injected commit failure".into());
            }
            if matches!(self, Self::FailAutopilotStat)
                && command == Some("show")
                && args.iter().any(|argument| argument == "--numstat")
            {
                return Err("injected stat failure".into());
            }
            let output = Git.run(cwd, args, index, stdin, cancel).await?;
            match (self, command) {
                (Self::CancelBeforeAutopilotCommit(source), Some("diff")) => source.cancel(),
                (Self::CancelAfterAutopilotCommit(source), Some("commit")) => {
                    assert!(output.status.success());
                    source.cancel();
                    return Err("injected interruption after ref update".into());
                }
                _ => {}
            }
            if matches!(self, Self::AddFileAfterReset)
                && output.status.success()
                && (args.first().is_some_and(|argument| argument == "reset")
                    || args.starts_with(&[OsString::from("read-tree"), OsString::from("--reset")]))
            {
                std::fs::write(cwd.join("arrived-after-reset"), b"do not delete")
                    .map_err(|error| error.to_string())?;
            }
            Ok(output)
        })
    }

    fn prepare<'a>(
        &'a self,
        cwd: &'a Path,
        command: &'a str,
        cancel: &'a CancelSignal,
    ) -> GitFuture<'a, Box<dyn RefTransaction>> {
        Box::pin(async move {
            let transaction = Git.prepare(cwd, command, cancel).await?;
            match self {
                Self::CheckoutAfterPrepare { external, branch }
                    if command.starts_with("delete ") =>
                {
                    external.git(&["symbolic-ref", "HEAD", branch]);
                }
                Self::PauseRescue { prepared, release } if command.starts_with("verify ") => {
                    prepared.notify_one();
                    release.notified().await;
                }
                _ => {}
            }
            Ok(transaction)
        })
    }
}

#[tokio::test]
async fn autopilot_git_cancellation_before_and_after_ref_update() {
    for after_commit in [false, true] {
        let repo = fixture();
        let state = repo.path.join("arbitrate-state");
        let (source, cancel) = CancelSource::new();
        let source = Arc::new(source);
        let scenario = if after_commit {
            Scenario::CancelAfterAutopilotCommit(source.clone())
        } else {
            Scenario::CancelBeforeAutopilotCommit(source.clone())
        };
        let creator = Arc::new(manager(&repo, &state, Some(scenario), false));
        let ctx = ExecContext::new(Arc::new(Policy::new(&repo.path, Preference::Yolo).unwrap()));
        let owner = IsolationWorktree::create(creator.clone(), &ctx)
            .await
            .unwrap();
        let path = owner.path().to_owned();
        let branch_ref = format!("refs/heads/{}", owner.branch());
        let base = ref_value(&repo, &branch_ref);
        std::fs::write(path.join("result"), "review me\n").unwrap();
        let evidence = owner.commit("result", &cancel).await.unwrap();
        assert!(cancel.is_cancelled());
        let head = ref_value(&repo, &branch_ref);
        if after_commit {
            assert_ne!(head, base);
            assert!(head.starts_with(&evidence.sha));
            assert!(!evidence.sha.is_empty());
            assert_eq!(
                evidence.diagnostic.as_deref(),
                Some("injected interruption after ref update")
            );
            assert_eq!(
                (evidence.files, evidence.insertions, evidence.deletions),
                (1, 1, 0)
            );
        } else {
            assert_eq!(head, base);
            assert!(evidence.sha.is_empty());
        }
        owner.release().unwrap();
        assert!(creator.list().is_empty());
        assert!(path.join("result").exists());
        assert_eq!(
            creator
                .list_from_disk(&CancelSource::new().1)
                .await
                .unwrap()
                .len(),
            1
        );
    }
}

#[tokio::test]
async fn autopilot_parallel_creation_in_a_fresh_repository() {
    let repo = fixture();
    let creator = Arc::new(manager(
        &repo,
        &repo.path.join("arbitrate-state"),
        None,
        false,
    ));
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let creator = creator.clone();
        jobs.spawn(async move {
            let ctx = ExecContext::new(Arc::new(
                Policy::new(&creator.project, Preference::Yolo).unwrap(),
            ));
            IsolationWorktree::create(creator, &ctx).await
        });
    }
    let mut trees = Vec::new();
    let mut errors = Vec::new();
    while let Some(job) = jobs.join_next().await {
        match job.unwrap() {
            Ok(tree) => trees.push(tree),
            Err(error) => errors.push(error),
        }
    }
    assert_eq!(trees.len(), 8, "{errors:?}");
    for tree in trees {
        tree.release().unwrap();
    }
    assert_eq!(
        creator
            .list_from_disk(&CancelSource::new().1)
            .await
            .unwrap()
            .len(),
        8
    );
}

#[tokio::test]
async fn autopilot_commit_preserves_merge_state() {
    for state in ["conflicted", "resolved", "quit"] {
        let repo = fixture();
        let creator = Arc::new(manager(
            &repo,
            &repo.path.join("arbitrate-state"),
            None,
            false,
        ));
        let ctx = ExecContext::new(Arc::new(Policy::new(&repo.path, Preference::Yolo).unwrap()));
        let owner = IsolationWorktree::create(creator.clone(), &ctx)
            .await
            .unwrap();
        let path = owner.path();
        let (_, cancel) = CancelSource::new();

        std::fs::write(repo.path.join("tracked"), b"other branch\n").unwrap();
        repo.git(&["commit", "-qam", "other"]);
        let other = repo.git(&["rev-parse", "HEAD"]);
        std::fs::write(path.join("tracked"), b"isolated branch\n").unwrap();
        creator
            .run(path, &["commit", "-qam", "isolated"], &cancel)
            .await
            .unwrap();
        let head = creator
            .run(path, &["rev-parse", "HEAD"], &cancel)
            .await
            .unwrap();
        let merge = creator
            .git
            .run(
                path,
                &["merge", "--no-edit", &other].map(OsString::from),
                None,
                b"",
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(merge.status.code(), Some(1), "{merge:?}");
        assert!(
            !creator
                .run(path, &["ls-files", "--unmerged"], &cancel)
                .await
                .unwrap()
                .is_empty()
        );
        if state == "resolved" {
            std::fs::write(path.join("tracked"), b"resolved\n").unwrap();
            creator
                .run(path, &["add", "tracked"], &cancel)
                .await
                .unwrap();
        } else if state == "quit" {
            creator
                .run(path, &["merge", "--quit"], &cancel)
                .await
                .unwrap();
        }
        let tracked = std::fs::read(path.join("tracked")).unwrap();
        std::fs::write(path.join("pending"), b"keep unstaged\n").unwrap();
        let index = creator
            .run(path, &["ls-files", "--stage"], &cancel)
            .await
            .unwrap();

        let result = owner.commit("pending conflict", &cancel).await;
        assert_eq!(
            creator
                .run(path, &["rev-parse", "HEAD"], &cancel)
                .await
                .unwrap(),
            head,
            "{state}: {result:?}"
        );
        assert_eq!(
            creator
                .run(path, &["ls-files", "--stage"], &cancel)
                .await
                .unwrap(),
            index,
            "{state}"
        );
        assert_eq!(std::fs::read(path.join("tracked")).unwrap(), tracked);
        assert_eq!(
            std::fs::read(path.join("pending")).unwrap(),
            b"keep unstaged\n"
        );
        if state != "quit" {
            let merge_head = creator
                .run(path, &["rev-parse", "--verify", "MERGE_HEAD"], &cancel)
                .await
                .unwrap();
            assert_eq!(String::from_utf8(merge_head).unwrap().trim(), other);
        }
        let diagnostic = result.unwrap_err();
        assert!(
            diagnostic.to_ascii_lowercase().contains("merge"),
            "{diagnostic}"
        );
        owner.release().unwrap();
    }
}

#[tokio::test]
async fn autopilot_commit_failure_leaves_reviewable_checkout() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let creator = Arc::new(manager(
        &repo,
        &state,
        Some(Scenario::FailAutopilotCommit),
        false,
    ));
    let ctx = ExecContext::new(Arc::new(Policy::new(&repo.path, Preference::Yolo).unwrap()));
    let owner = IsolationWorktree::create(creator.clone(), &ctx)
        .await
        .unwrap();
    let path = owner.path().to_owned();
    std::fs::write(path.join("result"), "keep staged changes").unwrap();
    let (_, cancel) = CancelSource::new();
    let error = owner.commit("result", &cancel).await.unwrap_err();
    assert!(error.contains("injected commit failure"), "{error}");
    owner.release().unwrap();
    assert!(creator.list().is_empty());
    assert_eq!(creator.status(&path, &cancel).await.unwrap(), 1);
    assert_eq!(
        std::fs::read_to_string(path.join("result")).unwrap(),
        "keep staged changes"
    );
}

#[tokio::test]
async fn autopilot_commit_skips_existing_commit_and_keeps_sha_when_stat_fails() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let creator = Arc::new(manager(
        &repo,
        &state,
        Some(Scenario::FailAutopilotStat),
        false,
    ));
    let ctx = ExecContext::new(Arc::new(Policy::new(&repo.path, Preference::Yolo).unwrap()));
    let owner = IsolationWorktree::create(creator.clone(), &ctx)
        .await
        .unwrap();
    let path = owner.path();
    let (_, cancel) = CancelSource::new();

    std::fs::write(path.join("result"), "new file\n").unwrap();
    let evidence = owner.commit("result", &cancel).await.unwrap();
    assert!(!evidence.sha.is_empty());
    assert_eq!(
        evidence.diagnostic.as_deref(),
        Some("injected stat failure")
    );
    assert_eq!(
        (evidence.files, evidence.insertions, evidence.deletions),
        (0, 0, 0)
    );

    std::fs::write(path.join("manual"), "separate local commit\n").unwrap();
    creator
        .run(path, &["add", "manual"], &cancel)
        .await
        .unwrap();
    creator
        .run(path, &["commit", "-qm", "made by child"], &cancel)
        .await
        .unwrap();
    let head = creator
        .run(path, &["rev-parse", "HEAD"], &cancel)
        .await
        .unwrap();
    assert!(
        owner
            .commit("already committed", &cancel)
            .await
            .unwrap()
            .sha
            .is_empty()
    );
    assert_eq!(
        creator
            .run(path, &["rev-parse", "HEAD"], &cancel)
            .await
            .unwrap(),
        head
    );
    owner.release().unwrap();
}

fn initial_time() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_750_000_000)
}

fn later_time() -> SystemTime {
    initial_time() + Duration::from_secs(48 * 3600 + 1)
}

fn manager(repo: &Fixture, state: &Path, test: Option<Scenario>, later: bool) -> Manager {
    let mut manager = Manager::new(&Paths::from_root(state.to_owned()), &repo.path).unwrap();
    manager.now = if later { later_time } else { initial_time };
    if let Some(test) = test {
        manager.git = Box::new(test);
    }
    manager
}

fn ref_value(repo: &Fixture, reference: &str) -> String {
    repo.git(&["for-each-ref", "--format=%(objectname)", reference])
}

#[tokio::test]
async fn worktree_unpinned_creation_is_usable_and_cleanable() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (_source, cancel) = CancelSource::new();
    let manager = manager(&repo, &state, Some(Scenario::FailPinCreate), false);
    let tree = manager.create("", "", &cancel).await.unwrap();
    assert!(ref_value(&repo, &pin(&tree.id)).is_empty());
    assert!(
        manager
            .take_warnings()
            .iter()
            .any(|warning| warning.contains("injected"))
    );
    assert_eq!(
        manager.cleanup(&tree.path, "keep", &cancel).await.unwrap(),
        Cleanup::Cleaned
    );
    assert!(!tree.path.exists());
    assert_eq!(
        ref_value(&repo, &format!("refs/heads/{}", tree.branch)),
        tree.base
    );
}

#[tokio::test]
async fn worktree_explicit_exit_retries_pin_without_deleting_unmerged_branch() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (_source, cancel) = CancelSource::new();
    let exiting = manager(&repo, &state, Some(Scenario::FailPinDelete), false);
    let tree = exiting.create("", "", &cancel).await.unwrap();
    let checkout = Fixture {
        path: tree.path.clone(),
    };
    std::fs::write(tree.path.join("tracked"), b"unmerged\n").unwrap();
    checkout.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qam",
        "unmerged",
    ]);
    let tip = checkout.git(&["rev-parse", "HEAD"]);
    assert_ne!(tip, tree.base);
    assert_eq!(
        exiting.cleanup(&tree.path, "keep", &cancel).await.unwrap(),
        Cleanup::Cleaned
    );
    assert!(!tree.path.exists());
    assert_eq!(ref_value(&repo, &pin(&tree.id)), tree.base);

    let restarted = manager(&repo, &state, None, true);
    assert_eq!(restarted.prune_orphans(1, &cancel).await.unwrap(), 1);
    assert!(ref_value(&repo, &pin(&tree.id)).is_empty());
    assert_eq!(
        ref_value(&repo, &format!("refs/heads/{}", tree.branch)),
        tip
    );
}

#[tokio::test]
async fn worktree_orphan_collection_rechecks_same_oid_checkout_after_prepare() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (_source, cancel) = CancelSource::new();
    let creator = manager(&repo, &state, None, false);
    let tree = creator.create("", "", &cancel).await.unwrap();
    drop(creator);

    let external_path = repo.path.join("external-worktree");
    repo.git(&[
        "worktree",
        "add",
        "--detach",
        external_path.to_str().unwrap(),
        "HEAD",
    ]);
    let branch = format!("refs/heads/{}", tree.branch);
    let gc = manager(
        &repo,
        &state,
        Some(Scenario::CheckoutAfterPrepare {
            external: Fixture {
                path: external_path.clone(),
            },
            branch: branch.clone(),
        }),
        true,
    );

    assert_eq!(gc.prune_orphans(1, &cancel).await.unwrap(), 0);
    assert!(!tree.path.exists());
    assert_eq!(ref_value(&repo, &pin(&tree.id)), tree.base);
    assert_eq!(ref_value(&repo, &branch), tree.base);
    assert!(
        gc.take_warnings()
            .iter()
            .any(|warning| warning.contains("branch in use after prepare"))
    );

    repo.git(&["worktree", "remove", external_path.to_str().unwrap()]);
    let restarted = manager(&repo, &state, None, true);
    assert_eq!(restarted.prune_orphans(1, &cancel).await.unwrap(), 1);
    assert!(ref_value(&repo, &pin(&tree.id)).is_empty());
    assert!(ref_value(&repo, &branch).is_empty());
}

#[tokio::test]
async fn worktree_failed_rescue_publication_leaves_worktree_intact() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (_source, cancel) = CancelSource::new();
    let manager = manager(&repo, &state, Some(Scenario::FailRescuePublish), false);
    let tree = manager.create("", "", &cancel).await.unwrap();
    let tracked = tree.path.join("tracked");
    let untracked = tree.path.join("untracked");
    std::fs::write(&tracked, [1, 0, 2]).unwrap();
    std::fs::write(&untracked, [3, 0, 4]).unwrap();
    let error = manager
        .cleanup(&tree.path, "discard", &cancel)
        .await
        .unwrap_err();
    assert!(error.contains("injected"), "{error}");
    assert_eq!(std::fs::read(tracked).unwrap(), [1, 0, 2]);
    assert_eq!(std::fs::read(untracked).unwrap(), [3, 0, 4]);
    assert_eq!(manager.list_from_disk(&cancel).await.unwrap().len(), 1);
    assert!(ref_value(&repo, RESCUES).is_empty());
}

#[tokio::test]
async fn worktree_gc_cannot_delete_a_prepared_rescue() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (_source, cancel) = CancelSource::new();
    let prepared = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let contributor = manager(
        &repo,
        &state,
        Some(Scenario::PauseRescue {
            prepared: prepared.clone(),
            release: release.clone(),
        }),
        false,
    );
    let tree = contributor.create("", "", &cancel).await.unwrap();
    std::fs::write(tree.path.join("untracked"), [3, 0, 4]).unwrap();

    let peer = manager(&repo, &state, None, true);
    let other_home: PathBuf = repo.path.join("second-state-root");
    let other = manager(&repo, &other_home, None, true);
    let (result, ()) = tokio::join!(contributor.cleanup(&tree.path, "discard", &cancel), async {
        tokio::time::timeout(Duration::from_secs(30), prepared.notified())
            .await
            .expect("rescue transaction prepared");
        assert_eq!(peer.prune_discarded(0, &cancel).await.unwrap(), 0);
        assert_eq!(other.prune_discarded(0, &cancel).await.unwrap(), 0);
        assert!(!ref_value(&repo, RESCUES).is_empty());
        release.notify_one();
    });
    assert!(matches!(
        result.unwrap(),
        Cleanup::Discarded { changes: 1, .. }
    ));
    assert_eq!(peer.prune_discarded(0, &cancel).await.unwrap(), 1);
    assert!(ref_value(&repo, RESCUES).is_empty());
}

#[tokio::test]
async fn worktree_discard_retains_files_that_arrive_after_rescue() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (_source, cancel) = CancelSource::new();
    let discarding = manager(&repo, &state, Some(Scenario::AddFileAfterReset), false);
    let tree = discarding.create("", "", &cancel).await.unwrap();
    std::fs::write(tree.path.join("tracked"), b"rescue this first\n").unwrap();
    let error = discarding
        .cleanup(&tree.path, "discard", &cancel)
        .await
        .unwrap_err();
    assert!(
        error.contains("rescue stash at refs/arbitrate/discarded/"),
        "{error}"
    );
    assert!(tree.path.is_dir());
    assert_eq!(
        std::fs::read(tree.path.join("arrived-after-reset")).unwrap(),
        b"do not delete"
    );
    assert!(!ref_value(&repo, RESCUES).is_empty());
}

#[tokio::test]
async fn worktree_create_failed_add_preserves_racing_checkout() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (_source, cancel) = CancelSource::new();
    let creator = manager(&repo, &state, Some(Scenario::RaceCheckoutBeforeAdd), false);
    let error = creator.create("racing", "", &cancel).await.unwrap_err();
    let rows = creator.list_from_disk(&cancel).await.unwrap();
    assert_eq!(rows.len(), 1, "{error}");
    assert!(rows[0].path.join("tracked").is_file());
    assert_eq!(rows[0].branch, "racing");
    assert!(error.contains(rows[0].path.to_str().unwrap()), "{error}");
    assert!(creator.list().is_empty());
}

#[tokio::test]
async fn worktree_create_cancel_during_save_never_publishes() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (source, cancel) = CancelSource::new();
    let mut creator = manager(&repo, &state, None, false);
    // Inject cancellation at the publication boundary without starving Git pipe I/O.
    let meta = creator.meta();
    creator.on_create_saved = Some(Box::new(move || {
        assert!(std::fs::read_dir(&meta).unwrap().any(|entry| {
            entry
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "json")
        }));
        source.cancel();
    }));
    let error = creator
        .create("cancel-save", "", &cancel)
        .await
        .unwrap_err();
    assert!(error.contains("cancelled"), "{error}");
    let (_source, fresh) = CancelSource::new();
    assert!(creator.list().is_empty());
    assert!(creator.list_from_disk(&fresh).await.unwrap().is_empty());
    assert!(ref_value(&repo, "refs/heads/cancel-save").is_empty());
    assert!(ref_value(&repo, OWNED).is_empty());
    assert!(std::fs::read_dir(creator.meta()).unwrap().all(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_some_and(|ext| ext == "lock")
    }));
}

#[tokio::test]
async fn isolated_worktree_cancel_at_publication_rolls_back_before_returning() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (source, cancel) = CancelSource::new();
    let ctx = ExecContext::with_cancel(
        Arc::new(Policy::new(&repo.path, Preference::Yolo).unwrap()),
        cancel,
    );
    let mut creator = manager(&repo, &state, None, false);
    creator.on_create_saved = Some(Box::new(move || source.cancel()));
    let creator = Arc::new(creator);
    match IsolationWorktree::create(creator.clone(), &ctx).await {
        Err(error) => assert!(error.is_cancelled(), "{error}"),
        Ok(owner) => {
            assert_eq!(owner.settle().await.unwrap(), Cleanup::Cleaned);
        }
    }
    let (_source, fresh) = CancelSource::new();
    assert!(creator.list().is_empty());
    assert!(creator.list_from_disk(&fresh).await.unwrap().is_empty());
    assert!(ref_value(&repo, OWNED).is_empty());
}

#[tokio::test]
async fn worktree_create_cancel_during_pin_rolls_back_checkout_and_branch() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (source, cancel) = CancelSource::new();
    let creator = manager(
        &repo,
        &state,
        Some(Scenario::CancelOnPinCreate(Arc::new(source))),
        false,
    );
    let err = creator
        .create("rollback-branch", "", &cancel)
        .await
        .unwrap_err();
    assert!(err.contains("cancelled"), "{err}");
    assert!(creator.list().is_empty());
    let (_, fresh) = CancelSource::new();
    let reader = manager(&repo, &state, None, false);
    assert!(reader.list_from_disk(&fresh).await.unwrap().is_empty());
    assert!(ref_value(&repo, "refs/heads/rollback-branch").is_empty());
    assert!(ref_value(&repo, OWNED).is_empty());
}

#[tokio::test]
async fn worktree_startup_gc_runs_orphan_pass_after_discard_pass_error() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (_source, cancel) = CancelSource::new();
    let creator = manager(&repo, &state, None, false);
    let tree = creator.create("", "", &cancel).await.unwrap();
    drop(creator);

    let mut gc = manager(&repo, &state, Some(Scenario::FailDiscardEnum), true);
    gc.now = || initial_time() + Duration::from_secs(168 * 3600 + 1);
    let warnings = gc.startup_gc(&cancel).await;
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("worktree: prune discarded:")),
        "{warnings:?}"
    );
    assert!(!tree.path.exists());
    assert!(ref_value(&repo, OWNED).is_empty());
}

#[tokio::test]
async fn worktree_orphan_pass_skips_non_positive_age_without_running_git() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (_source, cancel) = CancelSource::new();
    let guard = manager(&repo, &state, Some(Scenario::ForbidGit), true);
    assert_eq!(guard.prune_orphans(0, &cancel).await.unwrap(), 0);
    assert_eq!(guard.prune_orphans(-1, &cancel).await.unwrap(), 0);
}

#[tokio::test]
async fn worktree_discard_cutoff_boundaries_and_negative_age() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (_source, cancel) = CancelSource::new();
    // initial_time() = 1_750_000_000 = 2025-06-15 15:06:40 UTC
    // cutoff at +48h (1_750_172_800) with older_than = 48h is 2025-06-15 15:06:40 UTC.
    let before = "refs/arbitrate/discarded/20250615-150639-0000000000000001";
    let exact = "refs/arbitrate/discarded/20250615-150640-0000000000000002";
    let after = "refs/arbitrate/discarded/20250615-150641-0000000000000003";
    for name in [before, exact, after] {
        repo.git(&["update-ref", name, "HEAD"]);
    }
    let mut gc = manager(&repo, &state, None, false);
    gc.now = || initial_time() + Duration::from_secs(48 * 3600);
    assert_eq!(
        gc.prune_discarded(48 * 3_600_000_000_000, &cancel)
            .await
            .unwrap(),
        2
    );
    assert!(ref_value(&repo, before).is_empty());
    assert!(ref_value(&repo, exact).is_empty());
    assert!(!ref_value(&repo, after).is_empty());

    // Negative older_than shifts cutoff into the future (now - (-10s) = now + 10s), pruning `after`.
    gc.now = initial_time;
    assert_eq!(
        gc.prune_discarded(-10 * 1_000_000_000, &cancel)
            .await
            .unwrap(),
        1
    );
    assert!(ref_value(&repo, after).is_empty());
}

#[tokio::test]
async fn worktree_create_conflict_rollback_preserves_racing_branch() {
    let repo = fixture();
    let state = repo.path.join("arbitrate-state");
    let (_source, cancel) = CancelSource::new();
    let racing = manager(
        &repo,
        &state,
        Some(Scenario::RaceBranchBeforeAdd {
            repo: repo.path.clone(),
            branch: "raced-branch".into(),
        }),
        false,
    );
    let err = racing
        .create("raced-branch", "", &cancel)
        .await
        .unwrap_err();
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(
        ref_value(&repo, "refs/heads/raced-branch"),
        repo.git(&["rev-parse", "HEAD"])
    );
}
