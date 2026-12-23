use super::git::{GitRunner, check_config};
use crate::cancel::CancelSignal;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) async fn snapshot(
    git: &dyn GitRunner,
    tree: &Path,
    temp_root: &Path,
    cancel: &CancelSignal,
) -> Result<String, String> {
    let repo = Repo { git, tree, cancel };
    let snapshot = repo.trees(temp_root).await?;
    let index = repo
        .commit(&snapshot.index, &[&snapshot.head], "Arbitrate rescue index")
        .await?;
    let mut parents = vec![snapshot.head.as_str(), index.as_str()];
    let untracked;
    if let Some(tree) = &snapshot.untracked {
        untracked = repo
            .commit(tree, &[], "Arbitrate rescue untracked files")
            .await?;
        parents.push(&untracked);
    }
    let oid = repo
        .commit(&snapshot.worktree, &parents, "Arbitrate worktree rescue")
        .await?;
    if repo.read_snapshot(&oid).await? != snapshot {
        return Err("rescue object does not match the captured trees".into());
    }
    Ok(oid)
}

pub(super) async fn verify(
    git: &dyn GitRunner,
    tree: &Path,
    temp_root: &Path,
    oid: &str,
    cancel: &CancelSignal,
) -> Result<(), String> {
    let repo = Repo { git, tree, cancel };
    if repo.read_snapshot(oid).await? != repo.trees(temp_root).await? {
        return Err("worktree HEAD, index or files changed after the rescue snapshot".into());
    }
    Ok(())
}

pub(super) async fn check_tree(
    git: &dyn GitRunner,
    tree: &Path,
    cancel: &CancelSignal,
) -> Result<(), String> {
    check_config(git, tree, cancel).await?;
    let repo = Repo { git, tree, cancel };
    let head = repo
        .oid(&["rev-parse", "--verify", "HEAD^{commit}"], None)
        .await?;
    repo.check_index(&head, None).await?;
    Ok(())
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    head: String,
    index: String,
    worktree: String,
    untracked: Option<String>,
}

struct Repo<'a> {
    git: &'a dyn GitRunner,
    tree: &'a Path,
    cancel: &'a CancelSignal,
}

impl Repo<'_> {
    async fn run(
        &self,
        args: &[&str],
        index: Option<&Path>,
        stdin: &[u8],
    ) -> Result<Vec<u8>, String> {
        let argv: Vec<_> = args.iter().map(OsString::from).collect();
        let output = self
            .git
            .run(self.tree, &argv, index, stdin, self.cancel)
            .await?;
        if !output.status.success() {
            return Err(format!(
                "git {}: {}",
                args[0],
                String::from_utf8_lossy(&output.stderr).trim(),
            ));
        }
        Ok(output.stdout)
    }

    async fn oid(&self, args: &[&str], index: Option<&Path>) -> Result<String, String> {
        let bytes = self.run(args, index, b"").await?;
        let oid = std::str::from_utf8(&bytes)
            .map_err(|_| "non-UTF-8 Git object ID")?
            .trim_end_matches(['\r', '\n']);
        validate_oid(oid)?;
        Ok(oid.to_owned())
    }

    async fn trees(&self, temp_root: &Path) -> Result<Snapshot, String> {
        check_config(self.git, self.tree, self.cancel).await?;
        let head = self
            .oid(&["rev-parse", "--verify", "HEAD^{commit}"], None)
            .await?;
        let scratch = Scratch::new(temp_root).await?;
        let index = scratch.path.join("tracked-index");
        let real_index = self
            .run(
                &["rev-parse", "--path-format=absolute", "--git-path", "index"],
                None,
                b"",
            )
            .await?;
        let real_index = native_index_path(real_index)?;
        let metadata = tokio::fs::symlink_metadata(&real_index)
            .await
            .map_err(|error| format!("inspect Git index: {error}"))?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err("Git index is not a regular file".into());
        }
        tokio::fs::copy(&real_index, &index)
            .await
            .map_err(|error| format!("copy Git index: {error}"))?;
        let (mut paths, others) = self.check_index(&head, Some(&index)).await?;
        paths.extend_from_slice(&others);
        self.check_attributes(&paths).await?;
        let saved_index = self.oid(&["write-tree"], Some(&index)).await?;
        // Populate a fresh index without borrowing the original's stat cache.
        // The rescue must hash current file bytes even if mtime and size agree.
        let working_index = scratch.path.join("working-index");
        self.run(&["read-tree", &saved_index], Some(&working_index), b"")
            .await?;
        self.run(&["add", "-u"], Some(&working_index), b"").await?;
        let worktree = self.oid(&["write-tree"], Some(&working_index)).await?;
        let untracked = if others.is_empty() {
            None
        } else {
            let index = scratch.path.join("untracked-index");
            self.run(&["read-tree", "--empty"], Some(&index), b"")
                .await?;
            self.run(
                &[
                    "add",
                    "--force",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                Some(&index),
                &others,
            )
            .await?;
            Some(self.oid(&["write-tree"], Some(&index)).await?)
        };
        Ok(Snapshot {
            head,
            index: saved_index,
            worktree,
            untracked,
        })
    }

    async fn check_index(
        &self,
        head: &str,
        index: Option<&Path>,
    ) -> Result<(Vec<u8>, Vec<u8>), String> {
        let original_head = self.run(&["ls-tree", "-r", "-z", head], None, b"").await?;
        let stage = self.run(&["ls-files", "--stage", "-z"], index, b"").await?;
        if original_head
            .split(|byte| *byte == 0)
            .chain(stage.split(|byte| *byte == 0))
            .any(|record| record.starts_with(b"160000 "))
        {
            return Err("cannot rescue a worktree containing submodules".into());
        }
        if stage
            .split(|byte| *byte == 0)
            .filter(|record| !record.is_empty())
            .any(|record| {
                let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
                    return true;
                };
                !record[..tab].ends_with(b" 0")
            })
        {
            return Err("cannot remove a worktree with unresolved index entries".into());
        }
        let flags = self.run(&["ls-files", "-v", "-z"], index, b"").await?;
        if flags.split(|byte| *byte == 0).any(|entry| {
            entry
                .first()
                .is_some_and(|flag| *flag == b'S' || flag.is_ascii_lowercase())
        }) {
            return Err(
                "cannot rescue an index with skip-worktree or assume-unchanged paths".into(),
            );
        }
        let common = [
            "diff",
            "--cached",
            "--no-ext-diff",
            "--no-textconv",
            "--name-only",
            "-z",
        ];
        let mut visible = common.to_vec();
        visible.push("--ita-visible-in-index");
        let mut invisible = common.to_vec();
        invisible.push("--ita-invisible-in-index");
        if self.run(&visible, index, b"").await? != self.run(&invisible, index, b"").await? {
            return Err("cannot remove a worktree with intent-to-add index entries".into());
        }
        let tracked = self
            .run(&["ls-files", "--cached", "-z"], index, b"")
            .await?;
        let others = self
            .run(
                &["ls-files", "--others", "--exclude-standard", "-z"],
                index,
                b"",
            )
            .await?;
        let ignored = self
            .run(
                &[
                    "ls-files",
                    "--others",
                    "--ignored",
                    "--exclude-standard",
                    "-z",
                ],
                index,
                b"",
            )
            .await?;
        if [&others, &ignored].into_iter().any(|entries| {
            entries
                .split(|byte| *byte == 0)
                .any(|name| name.ends_with(b"/"))
        }) {
            return Err("cannot remove a worktree containing a nested repository".into());
        }
        Ok((tracked, others))
    }

    async fn check_attributes(&self, paths: &[u8]) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        let argv = ["config", "--null", "--get", "core.autocrlf"].map(OsString::from);
        let output = self
            .git
            .run(self.tree, &argv, None, b"", self.cancel)
            .await?;
        if output.status.success() {
            match output.stdout.as_slice() {
                b"false\0" | b"no\0" | b"off\0" | b"0\0" => {}
                _ => {
                    return Err(
                        "cannot rescue a worktree with automatic line ending conversion".into(),
                    );
                }
            }
        } else if output.status.code() != Some(1) {
            return Err(format!(
                "git config: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let attributes = self
            .run(
                &[
                    "check-attr",
                    "-z",
                    "--stdin",
                    "filter",
                    "working-tree-encoding",
                    "ident",
                    "text",
                    "eol",
                ],
                None,
                paths,
            )
            .await?;
        let Some(attributes) = attributes.strip_suffix(b"\0") else {
            return Err("git check-attr returned an incomplete response".into());
        };
        let values: Vec<_> = attributes.split(|byte| *byte == 0).collect();
        let records = values.chunks_exact(3);
        let expected = paths.iter().filter(|byte| **byte == 0).count() * 5;
        if !records.remainder().is_empty() || records.len() != expected {
            return Err("git check-attr returned an incomplete response".into());
        }
        if records
            .into_iter()
            .any(|record| !matches!(record[2], b"unspecified" | b"unset"))
        {
            return Err("cannot rescue paths with Git content conversion attributes".into());
        }
        Ok(())
    }

    async fn commit(&self, tree: &str, parents: &[&str], message: &str) -> Result<String, String> {
        let mut args = vec!["commit-tree", tree];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        args.extend(["-m", message]);
        self.oid(&args, None).await
    }

    async fn read_snapshot(&self, oid: &str) -> Result<Snapshot, String> {
        validate_oid(oid)?;
        let bytes = self
            .run(&["rev-list", "--parents", "-n", "1", oid], None, b"")
            .await?;
        let row = std::str::from_utf8(&bytes).map_err(|_| "invalid rescue parent list")?;
        let parents: Vec<_> = row.split_ascii_whitespace().collect();
        let (head, index, others) = match parents.as_slice() {
            [object, head, index] if *object == oid => (*head, *index, None),
            [object, head, index, others] if *object == oid => (*head, *index, Some(*others)),
            _ => return Err("unexpected rescue parent list".into()),
        };
        validate_oid(head)?;
        validate_oid(index)?;
        let untracked = if let Some(parent) = others {
            validate_oid(parent)?;
            Some(
                self.oid(
                    &["rev-parse", "--verify", &format!("{parent}^{{tree}}")],
                    None,
                )
                .await?,
            )
        } else {
            None
        };
        Ok(Snapshot {
            head: head.to_owned(),
            index: self
                .oid(
                    &["rev-parse", "--verify", &format!("{index}^{{tree}}")],
                    None,
                )
                .await?,
            worktree: self
                .oid(&["rev-parse", "--verify", &format!("{oid}^{{tree}}")], None)
                .await?,
            untracked,
        })
    }
}

fn validate_oid(oid: &str) -> Result<(), String> {
    if matches!(oid.len(), 40 | 64)
        && oid
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err("Git returned an invalid object ID".into())
    }
}

fn native_index_path(mut path: Vec<u8>) -> Result<PathBuf, String> {
    if path.pop() != Some(b'\n') {
        return Err("incomplete Git index path".into());
    }
    #[cfg(not(unix))]
    if path.last() == Some(&b'\r') {
        path.pop();
    }
    #[cfg(unix)]
    let native = {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(path)
    };
    #[cfg(not(unix))]
    let native = OsString::from(String::from_utf8(path).map_err(|_| "invalid Git index path")?);
    let native = PathBuf::from(native);
    if !native.is_absolute() {
        return Err("Git index path is not absolute".into());
    }
    Ok(native)
}

struct Scratch {
    path: PathBuf,
}

impl Scratch {
    async fn new(root: &Path) -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // The manager keeps this directory outside the worktree. Creating each
        // child exclusively avoids taking over a previous process's index.
        for _ in 0..32 {
            let next = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("rescue-{}-{next}", std::process::id()));
            match tokio::fs::create_dir(&path).await {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(format!("create rescue scratch directory: {error}")),
            }
        }
        Err("no unused rescue scratch directory".into())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::cancel::CancelSource;
    use crate::worktree::git::Git;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(in crate::worktree) struct Fixture {
        pub(in crate::worktree) path: PathBuf,
    }

    impl Fixture {
        pub(in crate::worktree) fn git(&self, args: &[&str]) -> String {
            let mut git = std::process::Command::new("git");
            for (name, _) in std::env::vars_os() {
                if name
                    .to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("GIT_")
                {
                    git.env_remove(name);
                }
            }
            let output = git
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env(
                    "GIT_CONFIG_GLOBAL",
                    if cfg!(windows) { "NUL" } else { "/dev/null" },
                )
                .current_dir(&self.path)
                .args(args)
                .output()
                .expect("Git runs");
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout)
                .expect("Git text")
                .trim()
                .to_owned()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    pub(in crate::worktree) fn fixture() -> Fixture {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-worktree-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).expect("isolated repository");
        let repo = Fixture { path };
        repo.git(&["init", "-q"]);
        repo.git(&["config", "user.name", "Fixture"]);
        repo.git(&["config", "user.email", "fixture@example.invalid"]);
        repo.git(&["config", "core.autocrlf", "false"]);
        std::fs::write(repo.path.join("tracked"), b"original\n").expect("tracked fixture");
        repo.git(&["add", "tracked"]);
        repo.git(&["commit", "-qm", "base"]);
        repo
    }

    #[tokio::test]
    async fn worktree_check_refuses_intent_to_add_index_entries() {
        let repo = fixture();
        let (_source, cancel) = CancelSource::new();
        std::fs::write(repo.path.join("pending"), b"future addition").unwrap();
        repo.git(&["add", "-N", "pending"]);
        let error = check_tree(&Git, &repo.path, &cancel)
            .await
            .expect_err("intent-to-add state cannot round trip");
        assert!(error.contains("intent-to-add"), "{error}");
    }

    #[tokio::test]
    async fn worktree_check_allows_ordinary_ignored_files_and_refuses_nested_repositories() {
        let repo = fixture();
        let (_source, cancel) = CancelSource::new();
        std::fs::write(repo.path.join(".git/info/exclude"), b"artefacts/\n").unwrap();
        let ignored = repo.path.join("artefacts");
        std::fs::create_dir(&ignored).unwrap();
        std::fs::write(ignored.join("ordinary-file"), b"scratch").unwrap();
        check_tree(&Git, &repo.path, &cancel)
            .await
            .expect("ordinary ignored files are allowed");

        let nested = Fixture { path: ignored };
        nested.git(&["init", "-q"]);
        let error = check_tree(&Git, &repo.path, &cancel)
            .await
            .expect_err("nested Git metadata must survive");
        assert!(error.contains("nested repository"), "{error}");
    }

    #[tokio::test]
    async fn worktree_rescue_round_trips_untracked_only() {
        let repo = fixture();
        let temporary = fixture();
        let (_source, cancel) = CancelSource::new();
        let untracked = repo.path.join("raw bytes");
        std::fs::write(&untracked, [1, 2, 0, 3]).unwrap();
        let oid = snapshot(&Git, &repo.path, &temporary.path, &cancel)
            .await
            .unwrap();
        verify(&Git, &repo.path, &temporary.path, &oid, &cancel)
            .await
            .unwrap();
        std::fs::remove_file(&untracked).unwrap();
        repo.git(&["stash", "apply", "--index", &oid]);
        assert_eq!(std::fs::read(untracked).unwrap(), [1, 2, 0, 3]);
    }

    #[tokio::test]
    async fn worktree_rescue_round_trips_staged_unstaged_and_untracked_bytes() {
        let repo = fixture();
        let temporary = fixture();
        let (_source, cancel) = CancelSource::new();
        let tracked = repo.path.join("tracked");
        let untracked = repo.path.join("untracked file");
        std::fs::write(&tracked, b"staged\n").unwrap();
        repo.git(&["add", "tracked"]);
        std::fs::write(&tracked, [0, 1, 2]).unwrap();
        std::fs::write(&untracked, [3, 0, 4]).unwrap();
        let index = repo.path.join(".git/index");
        let original_index = std::fs::read(&index).unwrap();
        let oid = snapshot(&Git, &repo.path, &temporary.path, &cancel)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&index).unwrap(), original_index);
        verify(&Git, &repo.path, &temporary.path, &oid, &cancel)
            .await
            .unwrap();
        std::fs::write(&untracked, [9, 0, 4]).unwrap();
        assert!(
            verify(&Git, &repo.path, &temporary.path, &oid, &cancel)
                .await
                .is_err()
        );
        repo.git(&["reset", "--hard"]);
        std::fs::remove_file(&untracked).unwrap();
        repo.git(&["stash", "apply", "--index", &oid]);
        assert_eq!(repo.git(&["show", ":tracked"]), "staged");
        assert_eq!(std::fs::read(tracked).unwrap(), [0, 1, 2]);
        assert_eq!(std::fs::read(untracked).unwrap(), [3, 0, 4]);
    }
}
