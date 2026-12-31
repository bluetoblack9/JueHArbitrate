use super::Preset;
use arbitrate_core::paths::canonical_project_root;
use arbitrate_tools::bgjob::{CaptureStatus, DEFAULT_WAIT_TIMEOUT, SpawnSpec, capture_process};
use arbitrate_tools::{cancel::CancelSignal, tools::bash::CommandGuard};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) struct Workspace {
    temp: tempfile::TempDir,
    cwd: PathBuf,
    state: PathBuf,
    pub(crate) preset: &'static Preset,
}

fn describe(err: impl std::fmt::Display) -> String {
    format!("benchmark workspace: {err}")
}

// Run local Git without caller-supplied index, object, config or worktree overrides.
async fn git(cwd: &Path, args: &[&str], cancel: &CancelSignal) -> Result<String, String> {
    if cancel.is_cancelled() {
        return Err(describe("cancelled"));
    }
    let env = arbitrate_core::childenv::sanitized(&[])
        .into_iter()
        .filter_map(|entry| {
            let (key, value) = entry.split_once('=')?;
            (!key.to_ascii_uppercase().starts_with("GIT_"))
                .then(|| (key.to_owned(), value.to_owned()))
        })
        .collect();
    let output = capture_process(
        SpawnSpec {
            program: "git".into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            cwd: Some(cwd.to_owned()),
            env: Some(env),
        },
        vec![
            ("GIT_TERMINAL_PROMPT".into(), "0".into()),
            ("GIT_ALLOW_PROTOCOL".into(), "file".into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            (
                "GIT_CONFIG_GLOBAL".into(),
                if cfg!(windows) { "NUL" } else { "/dev/null" }.into(),
            ),
        ],
        DEFAULT_WAIT_TIMEOUT,
        Some(cancel.clone()),
    )
    .await;
    if let Some(error) = output.cleanup_error {
        return Err(describe(format!("git {} cleanup failed: {error}", args[0])));
    }
    match output.status {
        CaptureStatus::Exited(0) => {}
        CaptureStatus::Cancelled => return Err(describe("cancelled")),
        CaptureStatus::TimedOut => return Err(describe(format!("git {} timed out", args[0]))),
        CaptureStatus::Failed(e) => return Err(describe(e)),
        CaptureStatus::Exited(code) => {
            return Err(describe(format!(
                "git {} exited {code}: {}",
                args[0],
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
    }
    Ok(String::from_utf8(output.stdout)
        .map_err(describe)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

impl Workspace {
    pub(crate) async fn prepare(
        caller: &Path,
        task: &str,
        cancel: &CancelSignal,
    ) -> Result<Self, String> {
        let preset = super::preset(task)?;
        let root = git(caller, &["rev-parse", "--show-toplevel"], cancel).await?;
        let source = canonical_project_root(Path::new(&root)).map_err(describe)?;
        let head = git(&source, &["rev-parse", "--verify", "HEAD^{commit}"], cancel).await?;
        let parent = canonical_project_root(&std::env::temp_dir()).map_err(describe)?;
        if parent.starts_with(&source) {
            return Err(describe(
                "temporary directory must be outside the source repository",
            ));
        }
        let temp = tempfile::Builder::new()
            .prefix("arbitrate-benchmark-")
            .tempdir_in(parent)
            .map_err(describe)?;
        let mut workspace = Self {
            cwd: temp.path().join("checkout"),
            state: temp.path().join("state"),
            temp,
            preset,
        };
        if let Err(error) = workspace.checkout(&root, &head, cancel).await {
            workspace
                .close()
                .map_err(|cleanup| format!("{error}; {cleanup}"))?;
            return Err(error);
        }
        Ok(workspace)
    }

    async fn checkout(
        &mut self,
        root: &str,
        head: &str,
        cancel: &CancelSignal,
    ) -> Result<(), String> {
        git(
            self.temp.path(),
            &[
                "clone",
                "--quiet",
                "--no-local",
                "--no-checkout",
                "--",
                root,
                "checkout",
            ],
            cancel,
        )
        .await?;
        git(&self.cwd, &["remote", "remove", "origin"], cancel).await?;
        git(
            &self.cwd,
            &["checkout", "--quiet", "--detach", head],
            cancel,
        )
        .await?;
        self.cwd = canonical_project_root(&self.cwd).map_err(describe)?;
        for name in ["Cargo.toml", "Cargo.lock", self.preset.target] {
            let path = self.cwd.join(name);
            if !path.is_file()
                || !canonical_project_root(&path)
                    .map_err(describe)?
                    .starts_with(&self.cwd)
            {
                return Err(describe(format!("missing or unsafe file: {name}")));
            }
        }
        std::fs::create_dir(&self.state).map_err(describe)?;
        if cancel.is_cancelled() {
            return Err(describe("cancelled"));
        }
        Ok(())
    }
    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }
    pub(crate) fn state_root(&self) -> &Path {
        &self.state
    }
    pub(crate) fn command_guard(&self) -> CommandGuard {
        let preset = self.preset;
        let restore = format!("git restore -- {}", preset.target);
        let diff = format!("git diff -- {}", preset.target);
        Arc::new(move |command| {
            let allowed = matches!(command, "git status" | "git status --short" | "git diff")
                || command == restore
                || command == diff
                || command == preset.build;
            (!allowed).then(|| {
                "only the benchmark build, inspection and single-file restore are allowed"
                    .to_owned()
            })
        })
    }
    pub(crate) fn close(self) -> Result<(), String> {
        let path = self.temp.path().display().to_string();
        self.temp
            .close()
            .map_err(|e| describe(format!("cleanup {path}: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrate_tools::cancel::CancelSource;
    use std::{fs, process::Command};

    const TARGET: &str = "crates/arbitrate-core/src/cache.rs";

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    fn committed_source(root: &Path) {
        git(root, &["init"]);
        git(root, &["config", "user.name", "Benchmark fixture"]);
        git(root, &["config", "user.email", "fixture@example.invalid"]);
        fs::create_dir_all(root.join("crates/arbitrate-core/src")).unwrap();
        for name in [TARGET, "Cargo.toml", "Cargo.lock"] {
            fs::write(root.join(name), "committed\n").unwrap();
        }
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "fixture"]);
    }

    #[tokio::test]
    async fn copies_pinned_head_for_each_run_and_preserves_source() {
        let (_source, cancel) = CancelSource::new();
        let fixture = tempfile::Builder::new()
            .prefix("benchmark source ")
            .tempdir()
            .unwrap();
        let root = fixture.path().canonicalize().unwrap();
        committed_source(&root);
        git(&root, &["config", "benchmark.fixture", "source-only"]);
        let head = git(&root, &["rev-parse", "HEAD"]);
        fs::write(root.join(TARGET), "index\n").unwrap();
        git(&root, &["add", TARGET]);
        fs::write(root.join(TARGET), "worktree\n").unwrap();
        fs::write(root.join("secret"), "untracked\n").unwrap();
        let index = fs::read(root.join(".git/index")).unwrap();

        let caller = root.join("crates/arbitrate-core");
        let (first, other) = tokio::join!(
            Workspace::prepare(&caller, "self-hosting", &cancel),
            Workspace::prepare(&caller, "self-hosting", &cancel),
        );
        let first = first.unwrap();
        let other = other.unwrap();
        assert_ne!(first.cwd(), other.cwd());
        assert!(!first.cwd().starts_with(&root));
        assert!(!first.state_root().starts_with(first.cwd()));
        assert_eq!(git(first.cwd(), &["rev-parse", "HEAD"]), head);
        assert_eq!(git(first.cwd(), &["remote"]), "");
        assert!(!first.cwd().join(".git/objects/info/alternates").exists());
        assert!(!first.cwd().join("secret").exists());
        assert!(
            !fs::read_to_string(first.cwd().join(".git/config"))
                .unwrap()
                .contains("source-only")
        );
        assert_eq!(
            fs::read_to_string(first.cwd().join(TARGET)).unwrap(),
            "committed\n"
        );

        let guard = first.command_guard();
        assert!(guard("cargo test --locked -p arbitrate-core").is_none());
        assert!(guard("git status --short").is_none());
        assert!(guard("git restore -- crates/arbitrate-core/src/cache.rs").is_none());
        for command in [
            "cargo check --locked -p arbitrate-core",
            "cargo test --locked -p arbitrate-core --target-dir /tmp/other",
            "cargo test --locked -p arbitrate-core\ngit status",
            "git status; git status",
            "git -C /tmp/other status",
            "git restore -- crates/arbitrate-core/src/types.rs",
            "git restore -- .",
        ] {
            assert!(guard(command).is_some(), "{command}");
        }

        fs::write(first.cwd().join(TARGET), "benchmark edit\n").unwrap();
        let removed_copy = first.cwd().to_owned();
        let removed_state = first.state_root().to_owned();
        first.close().unwrap();
        assert!(!removed_copy.exists());
        assert!(!removed_state.exists());
        assert_eq!(
            fs::read_to_string(other.cwd().join(TARGET)).unwrap(),
            "committed\n"
        );
        other.close().unwrap();
        assert_eq!(git(&root, &["rev-parse", "HEAD"]), head);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read_to_string(root.join(TARGET)).unwrap(), "worktree\n");
        assert_eq!(
            fs::read_to_string(root.join("secret")).unwrap(),
            "untracked\n"
        );
    }

    #[tokio::test]
    async fn rejects_non_repository_missing_committed_fixture_and_cancelled_runs() {
        let (source, cancel) = CancelSource::new();
        let fixture = tempfile::tempdir().unwrap();
        assert!(
            Workspace::prepare(fixture.path(), "self-hosting", &cancel)
                .await
                .is_err()
        );
        committed_source(fixture.path());
        fs::write(
            fixture.path().join("crates/arbitrate-core/src/types.rs"),
            "untracked types",
        )
        .unwrap();
        assert!(
            Workspace::prepare(fixture.path(), "fim-patch", &cancel)
                .await
                .is_err()
        );
        source.cancel();
        assert!(
            Workspace::prepare(fixture.path(), "self-hosting", &cancel)
                .await
                .err()
                .unwrap()
                .contains("cancel")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn refuses_a_committed_target_that_links_outside_the_copy() {
        let (_source, cancel) = CancelSource::new();
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        let outside = fixture.path().join("outside");
        fs::create_dir(&source).unwrap();
        fs::write(&outside, "outside").unwrap();
        committed_source(&source);
        fs::remove_file(source.join(TARGET)).unwrap();
        std::os::unix::fs::symlink(&outside, source.join(TARGET)).unwrap();
        git(&source, &["add", TARGET]);
        git(&source, &["commit", "-m", "link"]);
        assert!(
            Workspace::prepare(&source, "self-hosting", &cancel)
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(outside).unwrap(), "outside");
    }
}
