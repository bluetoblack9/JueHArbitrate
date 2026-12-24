//! Per-session foreground delegation. The tool owns the task through settlement.
mod runner;
use crate::Lane;
use arbitrate_core::cache::Tracker;
use arbitrate_state::{
    session::{Session, validate_id},
    subagents::{Event, ListFilter, ListOutcome, SubagentStore, Tokens},
};
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource, ExecContext},
    permission::Policy,
    registry::ToolError,
    spawner::{
        AgentSpawner, Isolation, ResolveError, ResolvedTemplate, SpawnFuture, SpawnRequest,
        SpawnResult, SpawnStatus, Templates, format_completed, format_failed,
    },
    tools::{SessionTools, memorytool::ClockFn, worktree::IsolationWorktree},
    worktree::{self, Cleanup},
};
pub(crate) use runner::{LiveLane, Production};
use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock, RwLock, Weak},
};
use tokio::sync::Semaphore;

#[derive(Default, Clone)]
pub struct Routes {
    pub deepseek: Option<Lane>,
    pub glm: Option<Lane>,
    pub opencode: Option<Lane>,
}

struct Running {
    cancel: Arc<CancelSource>,
    killed: bool,
}

pub(crate) struct Context {
    pub templates: Templates,
    pub store: SubagentStore,
    pub clock: ClockFn,
    pub tracker: Arc<Tracker>,
    pub policy: Arc<Policy>,
    pub active_id: Arc<RwLock<String>>,
    pub worktrees: Option<Arc<worktree::Manager>>,
    pub on_diagnostic: Arc<dyn Fn(String) + Send + Sync>,
}

pub struct Manager {
    context: Context,
    parent: OnceLock<Weak<SessionTools>>,
    capacity: Semaphore,
    active: Mutex<HashMap<String, Running>>,
    runner: Arc<dyn Runner>,
}

struct Job {
    id: String,
    started: i64,
    request: SpawnRequest,
    template: ResolvedTemplate,
    policy: Arc<Policy>,
    tools: Arc<SessionTools>,
    cancel: CancelSignal,
    tracker: Arc<Tracker>,
}

struct RunResult {
    summary: String,
    session: Session,
}

enum Failure {
    Canceled,
    Timeout,
    Error(String),
}

struct Outcome {
    result: Result<RunResult, Failure>,
    warnings: Vec<String>,
    safe_to_clean: bool,
}

impl Outcome {
    fn error(error: String) -> Self {
        Self {
            result: Err(Failure::Error(error)),
            warnings: vec![],
            safe_to_clean: true,
        }
    }
}

trait Runner: Send + Sync {
    fn run(self: Arc<Self>, job: Job) -> Pin<Box<dyn Future<Output = Outcome> + Send>>;
}

fn failed(id: &str, reason: &str, hint: &str) -> SpawnResult {
    SpawnResult {
        subagent_id: id.into(),
        status: if reason == "killed" {
            SpawnStatus::Killed
        } else {
            SpawnStatus::Failed
        },
        output: format_failed(id, reason, hint),
        diagnostics: vec![],
    }
}

impl Manager {
    pub(crate) fn new(context: Context, runner: Production, limit: usize) -> Self {
        Self::with_runner(context, Arc::new(runner), limit)
    }

    fn with_runner(context: Context, runner: Arc<dyn Runner>, limit: usize) -> Self {
        Self {
            context,
            parent: OnceLock::new(),
            capacity: Semaphore::new(limit),
            active: Mutex::default(),
            runner,
        }
    }

    pub(crate) fn bind(&self, parent: &Arc<SessionTools>) {
        self.parent
            .set(Arc::downgrade(parent))
            .expect("one registry per session");
    }

    pub fn active_count(&self) -> usize {
        self.active.lock().unwrap().len()
    }

    pub fn kill(&self, id: &str) -> Result<(), String> {
        let cancel = {
            let mut active = self.active.lock().unwrap();
            let task = active
                .get_mut(id)
                .ok_or("unknown or no longer active subagent")?;
            task.killed = true;
            task.cancel.clone()
        };
        cancel.cancel();
        Ok(())
    }

    pub async fn list_project(&self, filter: ListFilter) -> Result<ListOutcome, String> {
        let store = self.context.store.clone();
        tokio::task::spawn_blocking(move || store.list_project(&filter))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    }

    async fn delegate(
        &self,
        ctx: ExecContext,
        req: SpawnRequest,
    ) -> Result<SpawnResult, ToolError> {
        let c = &self.context;
        if !Arc::ptr_eq(ctx.policy(), &c.policy) {
            return Err(ToolError::Execution("agent: invalid parent policy".into()));
        }
        let parent = self
            .parent
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| ToolError::Execution("agent: parent unavailable".into()))?;
        let template = match c.templates.resolve(&ctx, &req, &parent.registry().names()) {
            Ok(t) => t,
            Err(ResolveError::Tool(e)) => return Err(e),
            Err(ResolveError::Failure { reason, hint }) => return Ok(failed("", reason, &hint)),
        };
        let parent_id = c.active_id.read().unwrap().clone();
        if validate_id(&parent_id).is_err() {
            return Ok(failed("", "spawn_error", "no active parent session"));
        }
        if ctx.is_cancelled() {
            return Ok(failed("", "canceled", "parent turn cancelled"));
        }
        let Ok(_slot) = self.capacity.try_acquire() else {
            return Ok(failed(
                "",
                "too_many_subagents",
                "retry after one completes",
            ));
        };
        let tree = match req.isolation {
            Isolation::None => None,
            Isolation::Worktree => {
                let Some(mgr) = &c.worktrees else {
                    return Ok(failed("", "spawn_error", "worktree manager unavailable"));
                };
                match IsolationWorktree::create(mgr.clone(), &ctx).await {
                    Ok(t) => Some(t),
                    Err(ToolError::Execution(e)) => return Ok(failed("", "spawn_error", &e)),
                    Err(ToolError::Cancelled(_)) => {
                        return Ok(failed("", "canceled", "parent turn cancelled"));
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        let path = tree.as_ref().map(|t| t.path().to_owned());
        let (mut result, safe) = self
            .start(&ctx, req, template, parent, parent_id, path)
            .await;
        if let Some(tree) = tree {
            let path = tree.path().display().to_string();
            let branch = tree.branch().to_owned();
            let cleanup = if safe {
                tree.settle().await
            } else {
                Err("could not confirm child shutdown".into())
            };
            match cleanup {
                Ok(Cleanup::Cleaned) => {}
                Ok(Cleanup::Kept { changes, .. }) => result.output.push_str(&format!(
                    "\n— worktree: {path} (branch {branch}, {changes} changes)"
                )),
                Ok(Cleanup::Discarded { .. }) => unreachable!("keep never discards"),
                Err(e) => {
                    result.output.push_str(&format!(
                        "\n— worktree cleanup error: {e} (path={path} branch={branch})"
                    ));
                    let label = if result.subagent_id.is_empty() {
                        format!(
                            "subagent: worktree cleanup error: {e} (path={path} branch={branch})"
                        )
                    } else {
                        format!(
                            "subagent {}: worktree cleanup error: {e} (path={path} branch={branch})",
                            result.subagent_id
                        )
                    };
                    result.diagnostics.push(label);
                }
            }
        }
        for diagnostic in &result.diagnostics {
            (c.on_diagnostic)(diagnostic.clone());
        }
        Ok(result)
    }

    async fn start(
        &self,
        ctx: &ExecContext,
        request: SpawnRequest,
        template: ResolvedTemplate,
        tools: Arc<SessionTools>,
        parent: String,
        path: Option<PathBuf>,
    ) -> (SpawnResult, bool) {
        let c = &self.context;
        if ctx.is_cancelled() {
            return (failed("", "canceled", "parent turn cancelled"), true);
        }
        let cwd = path.clone().unwrap_or_else(|| c.policy.cwd());
        let policy = match c.policy.spawn(cwd, template.restriction) {
            Ok(policy) => Arc::new(policy),
            Err(e) => return (failed("", "spawn_error", &e.to_string()), true),
        };
        let started = (c.clock)();
        let store = c.store.clone();
        let name = template.name.clone();
        let description = request.description.clone();
        let parent_turn = request.parent_turn as u64;
        let p = parent.clone();
        let opened = tokio::task::spawn_blocking(move || {
            let id = match store.allocate(&p, started) {
                Ok(id) => id,
                Err(e) => return Err(failed("", "spawn_error", &e.to_string())),
            };
            let event =
                Event::started(id.clone(), started, p, parent_turn, name, description, path);
            store
                .append_event(&event)
                .map_err(|e| failed(&id, "spawn_error", &format!("write index: {e}")))?;
            Ok(id)
        })
        .await;
        let id = match opened {
            Ok(Ok(id)) => id,
            Ok(Err(e)) => return (e, true),
            Err(e) => return (failed("", "spawn_error", &e.to_string()), true),
        };
        let tracker = Arc::new(Tracker::new());
        c.tracker.adopt_child(&tracker);
        struct ActiveGuard<'a> {
            active: &'a Mutex<HashMap<String, Running>>,
            id: String,
            cancel: Arc<CancelSource>,
            armed: bool,
        }
        impl ActiveGuard<'_> {
            fn disarm(mut self) -> bool {
                self.armed = false;
                self.active
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&self.id)
                    .is_some_and(|task| task.killed)
            }
        }
        impl Drop for ActiveGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    self.cancel.cancel();
                    self.active
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&self.id);
                }
            }
        }

        let (source, cancel) = CancelSource::new();
        let source = Arc::new(source);
        self.active.lock().unwrap().insert(
            id.clone(),
            Running {
                cancel: source.clone(),
                killed: false,
            },
        );
        let guard = ActiveGuard {
            active: &self.active,
            id: id.clone(),
            cancel: source.clone(),
            armed: true,
        };
        if ctx.is_cancelled() {
            source.cancel()
        }
        let job = Job {
            id: id.clone(),
            started,
            request,
            template,
            policy,
            tools,
            cancel,
            tracker,
        };
        let runner = self.runner.clone();
        let mut task = tokio::spawn(async move { runner.run(job).await });
        let outcome = tokio::select! {
            result=&mut task=>result,
            ()=ctx.cancelled()=>{source.cancel();task.await}
        };
        let killed = guard.disarm();
        let outcome = outcome.unwrap_or_else(|_| Outcome {
            safe_to_clean: false,
            ..Outcome::error("child runner aborted".into())
        });
        let safe = outcome.safe_to_clean;
        (self.finish(id, parent, killed, outcome).await, safe)
    }

    async fn finish(
        &self,
        id: String,
        parent: String,
        killed: bool,
        outcome: Outcome,
    ) -> SpawnResult {
        let now = (self.context.clock)();
        let mut diagnostics = outcome.warnings;
        let (mut result, event, transcript) = match outcome.result {
            Ok(run) if !run.summary.is_empty() => {
                let usage = run.session.usage;
                let tokens = Tokens {
                    prompt: usage.prompt_tokens.max(0) as u64,
                    completion: usage.completion_tokens.max(0) as u64,
                    cache_hit: usage.prompt_cache_hit_tokens.max(0) as u64,
                };
                let output = format_completed(
                    &id,
                    &run.summary,
                    run.session.turns as usize,
                    usage.prompt_tokens.saturating_add(usage.completion_tokens),
                );
                (
                    SpawnResult {
                        subagent_id: id.clone(),
                        status: SpawnStatus::Completed,
                        output,
                        diagnostics: vec![],
                    },
                    Event::completed(id.clone(), now, tokens),
                    Some(run.session),
                )
            }
            _ if killed => (
                failed(&id, "killed", "terminated by user"),
                Event::killed(id.clone(), now),
                None,
            ),
            other => {
                let (reason, hint) = match other {
                    Err(Failure::Canceled) => ("canceled", "parent turn cancelled".to_string()),
                    Err(Failure::Timeout) => ("timeout", "deadline exceeded".to_string()),
                    Err(Failure::Error(e)) => ("spawn_error", e),
                    Ok(_) => ("spawn_error", "empty child summary".to_string()),
                };
                (
                    failed(&id, reason, &hint),
                    Event::failed(id.clone(), now, reason.into()),
                    None,
                )
            }
        };
        let store = self.context.store.clone();
        let report = tokio::task::spawn_blocking(move || {
            let mut warnings = Vec::new();
            if let Some(mut session) = transcript
                && let Err(e) = store.save_transcript(&parent, &mut session, now)
            {
                warnings.push(format!("transcript: {e}"));
            }
            if let Err(e) = store.append_event(&event) {
                warnings.push(format!("terminal index: {e}"))
            }
            warnings
        })
        .await
        .unwrap_or_else(|e| vec![e.to_string()]);
        diagnostics.extend(report);
        result.diagnostics = diagnostics
            .into_iter()
            .map(|d| format!("subagent {id}: {d}"))
            .collect();
        result
    }
}

impl AgentSpawner for Manager {
    fn spawn(&self, ctx: ExecContext, request: SpawnRequest) -> SpawnFuture<'_> {
        Box::pin(self.delegate(ctx, request))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrate_core::{
        agenttypes::{Set, builtins},
        paths::Paths,
        types::Message,
    };
    use arbitrate_state::{
        session::generate_id_at,
        subagents::{ListFilter, Status},
    };
    use arbitrate_tools::{
        askuser, bgjob, lspclient,
        permission::{Policy, Preference, Workflow},
        registry::Registry,
        tools::{
            BuiltinDependencies, MemoryDependencies, SessionOptions, assemble_session, bash,
            skillinstall,
        },
    };
    use std::{
        path::Path,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    use tokio::sync::{Notify, mpsc};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "subagent-mod-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(arbitrate_core::paths::canonical_project_root(&path).unwrap())
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn git(cwd: &Path, home: &Path, args: &[&str]) -> String {
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(cwd)
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn init_git_repo(cwd: &Path, home: &Path) {
        std::fs::create_dir_all(home).unwrap();
        git(cwd, home, &["init", "-q"]);
        std::fs::write(cwd.join("tracked.txt"), "base\n").unwrap();
        std::fs::write(cwd.join(".gitignore"), "/.arbitrate/\n").unwrap();
        git(cwd, home, &["add", "--", "tracked.txt", ".gitignore"]);
        git(cwd, home, &["commit", "-q", "-m", "init"]);
    }

    struct FnRunner<F>(F);
    impl<F, Fut> Runner for FnRunner<F>
    where
        F: Fn(Job) -> Fut + Send + Sync,
        Fut: Future<Output = Outcome> + Send + 'static,
    {
        fn run(self: Arc<Self>, job: Job) -> Pin<Box<dyn Future<Output = Outcome> + Send>> {
            Box::pin((self.0)(job))
        }
    }

    fn make_child_session(id: &str, cwd: &Path, summary: &str) -> Session {
        let mut s = Session::new("model", &cwd.display().to_string(), "", false, false).unwrap();
        s.id = id.to_owned();
        s.messages.push(Message {
            role: "assistant".into(),
            content: summary.to_owned(),
            ..Default::default()
        });
        s.committed_message_count = s.messages.len();
        s.turns = 1;
        s
    }

    fn req(description: &str, prompt: &str, isolation: Isolation) -> SpawnRequest {
        SpawnRequest {
            description: description.into(),
            prompt: prompt.into(),
            agent_type: "general-purpose".into(),
            provider: String::new(),
            model: String::new(),
            isolation,
            parent_turn: 1,
        }
    }

    async fn setup_manager(
        cwd: &Path,
        paths: &Paths,
        pref: Preference,
        with_worktrees: bool,
        limit: usize,
        runner: Arc<dyn Runner>,
    ) -> (
        Arc<Manager>,
        Arc<Policy>,
        Arc<SessionTools>,
        String,
        Arc<Mutex<Vec<String>>>,
    ) {
        let policy = Arc::new(Policy::new(cwd, pref).unwrap());
        let (_src, cancel) = CancelSource::new();
        let deps = BuiltinDependencies {
            worktrees: None,
            ask_user: Arc::new(askuser::Policy::new(askuser::Mode::Disabled)),
            proposal_sink: Arc::new(NoSink),
            proposal: Default::default(),
            plan: Arc::new(arbitrate_tools::tools::plan::Plan::new(None)),
            jobs: Arc::new(bgjob::Manager::new()),
            lsp: Arc::new(lspclient::Manager::new(cwd)),
            bash: bash::BashOptions::default(),
            skills: Arc::new(arbitrate_state::skill::SkillSet::new()),
            skill_stats: None,
            skill_install: skillinstall::SkillInstallOptions {
                cwd: cwd.to_path_buf(),
                user_skills_dir: paths.user_skills(),
                tarball_fetcher: None,
                git_fetcher: None,
            },
            memory: MemoryDependencies {
                project: None,
                clock: Arc::new(|| 1_700_000_000),
                enqueue: None,
            },
            deepseek: None,
        };
        let tools = Arc::new(
            assemble_session(
                Registry::new(),
                deps,
                SessionOptions::default(),
                None,
                &cancel,
            )
            .await
            .unwrap(),
        );
        let mut set = Set::default();
        for def in builtins() {
            set.add(def);
        }
        let parent_id = generate_id_at(1_700_000_000).unwrap();
        let diagnostics = Arc::new(Mutex::new(Vec::new()));
        let sink = diagnostics.clone();
        let worktrees =
            with_worktrees.then(|| Arc::new(worktree::Manager::new(paths, cwd).unwrap()));
        let context = Context {
            templates: Templates::new(Arc::new(set)),
            store: SubagentStore::new(paths, cwd),
            clock: Arc::new(|| 1_700_000_000),
            tracker: Arc::new(Tracker::new()),
            policy: policy.clone(),
            active_id: Arc::new(RwLock::new(parent_id.clone())),
            worktrees,
            on_diagnostic: Arc::new(move |msg| sink.lock().unwrap().push(msg)),
        };
        let manager = Arc::new(Manager::with_runner(context, runner, limit));
        manager.bind(&tools);
        (manager, policy, tools, parent_id, diagnostics)
    }

    struct NoSink;
    impl arbitrate_tools::tools::propose::Sink for NoSink {
        fn approved(&self, _: &[String], _: bool) {}
        fn adjust_requested(&self, _: &str) {}
        fn cancelled(&self) {}
    }

    #[tokio::test]
    async fn duplicate_kill_writes_a_single_killed_terminal_event() {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(dir.0.join("home"));
        let (entered_tx, mut entered_rx) = mpsc::unbounded_channel();
        let release = Arc::new(Notify::new());
        let rel_runner = release.clone();
        let runner = Arc::new(FnRunner(move |job: Job| {
            let entered_tx = entered_tx.clone();
            let rel = rel_runner.clone();
            Box::pin(async move {
                entered_tx.send(job.id.clone()).unwrap();
                job.cancel.cancelled().await;
                rel.notified().await;
                Outcome {
                    result: Err(Failure::Canceled),
                    warnings: vec![],
                    safe_to_clean: true,
                }
            })
        }));

        let (manager, policy, tools, _, diagnostics) =
            setup_manager(&cwd, &paths, Preference::Deny, false, 2, runner).await;
        let ctx = ExecContext::new(policy);
        let handle = tokio::spawn({
            let manager = manager.clone();
            async move {
                manager
                    .spawn(ctx, req("killable", "hold until killed", Isolation::None))
                    .await
                    .unwrap()
            }
        });

        let id = tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(manager.active_count(), 1);
        manager.kill(&id).unwrap();
        manager.kill(&id).unwrap();
        release.notify_one();

        let res = handle.await.unwrap();
        assert_eq!(res.subagent_id, id);
        assert_eq!(res.status, SpawnStatus::Killed);
        assert!(res.output.starts_with("[agent: failed reason=killed]"));
        assert!(res.diagnostics.is_empty());
        assert!(manager.kill(&id).is_err());
        assert_eq!(manager.active_count(), 0);
        assert!(diagnostics.lock().unwrap().is_empty());

        let raw = std::fs::read_to_string(paths.subagents_index(&cwd)).unwrap();
        let lines: Vec<serde_json::Value> = raw
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["event"], "started");
        assert_eq!(lines[1]["event"], "killed");
        assert_eq!(lines[0]["sub_sid"], lines[1]["sub_sid"]);

        let listed = manager.list_project(ListFilter::default()).await.unwrap();
        assert!(listed.diagnostics.is_empty());
        assert_eq!(listed.subagents.len(), 1);
        assert_eq!(listed.subagents[0].status, Status::Killed);
        assert!(tools.shutdown().await.is_empty());
    }

    #[tokio::test]
    async fn runner_panic_isolation_preserves_worktree_releases_slot_and_emits_diagnostic() {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        let home = dir.0.join("home");
        std::fs::create_dir_all(&cwd).unwrap();
        init_git_repo(&cwd, &home);
        let paths = Paths::from_root(&home);

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_runner = calls.clone();
        let runner = Arc::new(FnRunner(move |job: Job| {
            let n = calls_runner.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if n == 0 {
                    panic!("simulated child runner panic");
                }
                Outcome {
                    result: Ok(RunResult {
                        summary: "recovered".into(),
                        session: make_child_session(&job.id, &job.policy.cwd(), "recovered"),
                    }),
                    warnings: vec![],
                    safe_to_clean: true,
                }
            })
        }));

        let (manager, policy, tools, _, diagnostics) =
            setup_manager(&cwd, &paths, Preference::Yolo, true, 1, runner).await;
        let ctx = ExecContext::new(policy);

        let panicked = manager
            .spawn(ctx.clone(), req("panicky", "boom", Isolation::Worktree))
            .await
            .unwrap();
        assert_eq!(panicked.status, SpawnStatus::Failed);
        assert!(
            panicked
                .output
                .starts_with("[agent: failed reason=spawn_error]"),
            "{}",
            panicked.output
        );
        assert!(
            panicked.output.contains("child runner aborted"),
            "{}",
            panicked.output
        );
        assert!(
            panicked
                .output
                .contains("\n— worktree cleanup error: could not confirm child shutdown"),
            "{}",
            panicked.output
        );
        assert_eq!(panicked.diagnostics.len(), 1);
        assert!(
            panicked.diagnostics[0].contains(&panicked.subagent_id)
                && panicked.diagnostics[0]
                    .contains("worktree cleanup error: could not confirm child shutdown"),
            "{:?}",
            panicked.diagnostics
        );
        assert_eq!(
            *diagnostics.lock().unwrap(),
            panicked.diagnostics,
            "on_diagnostic must receive panic cleanup warning"
        );
        assert_eq!(manager.active_count(), 0);

        let listed = manager.list_project(ListFilter::default()).await.unwrap();
        assert_eq!(listed.subagents.len(), 1);
        assert_eq!(listed.subagents[0].status, Status::Failed);
        assert_eq!(listed.subagents[0].reason.as_deref(), Some("spawn_error"));
        let wt_path = listed.subagents[0]
            .worktree_path
            .as_ref()
            .expect("started event recorded worktree_path");
        assert!(
            wt_path.is_dir(),
            "worktree must remain when safe_to_clean=false"
        );

        // Concurrency slot released and parent manager remains healthy.
        let ok = manager
            .spawn(ctx, req("healthy", "recover", Isolation::None))
            .await
            .unwrap();
        assert_eq!(ok.status, SpawnStatus::Completed);
        assert!(ok.output.starts_with("[agent: completed] recovered"));
        assert!(tools.shutdown().await.is_empty());
    }

    #[tokio::test]
    async fn worktree_cleanup_failure_preserves_original_outcome_and_delivers_diagnostic() {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        let home = dir.0.join("home");
        std::fs::create_dir_all(&cwd).unwrap();
        init_git_repo(&cwd, &home);
        let paths = Paths::from_root(&home);

        let mode = Arc::new(AtomicUsize::new(0));
        let mode_runner = mode.clone();
        let runner = Arc::new(FnRunner(move |job: Job| {
            let which = mode_runner.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                // Corrupt the isolated worktree's .git pointer so settle() fails.
                std::fs::remove_file(job.policy.cwd().join(".git")).unwrap();
                if which == 0 {
                    Outcome {
                        result: Ok(RunResult {
                            summary: "preserved success".into(),
                            session: make_child_session(
                                &job.id,
                                &job.policy.cwd(),
                                "preserved success",
                            ),
                        }),
                        warnings: vec![],
                        safe_to_clean: true,
                    }
                } else {
                    Outcome::error("preserved error".into())
                }
            })
        }));

        let (manager, policy, tools, _, diagnostics) =
            setup_manager(&cwd, &paths, Preference::Yolo, true, 2, runner).await;
        let ctx = ExecContext::new(policy);

        let ok = manager
            .spawn(
                ctx.clone(),
                req("ok-wt", "succeed then break git", Isolation::Worktree),
            )
            .await
            .unwrap();
        assert_eq!(ok.status, SpawnStatus::Completed);
        assert!(
            ok.output
                .starts_with("[agent: completed] preserved success"),
            "{}",
            ok.output
        );
        assert!(
            ok.output.contains("\n— worktree cleanup error:"),
            "{}",
            ok.output
        );
        assert_eq!(ok.diagnostics.len(), 1);
        assert!(
            ok.diagnostics[0].starts_with(&format!(
                "subagent {}: worktree cleanup error:",
                ok.subagent_id
            )),
            "{:?}",
            ok.diagnostics
        );

        let err = manager
            .spawn(
                ctx,
                req("err-wt", "fail then break git", Isolation::Worktree),
            )
            .await
            .unwrap();
        assert_eq!(err.status, SpawnStatus::Failed);
        assert!(
            err.output
                .starts_with("[agent: failed reason=spawn_error] preserved error"),
            "{}",
            err.output
        );
        assert!(
            err.output.contains("\n— worktree cleanup error:"),
            "{}",
            err.output
        );
        assert_eq!(err.diagnostics.len(), 1);
        assert!(
            err.diagnostics[0].starts_with(&format!(
                "subagent {}: worktree cleanup error:",
                err.subagent_id
            )),
            "{:?}",
            err.diagnostics
        );

        let emitted = diagnostics.lock().unwrap().clone();
        assert_eq!(
            emitted,
            vec![ok.diagnostics[0].clone(), err.diagnostics[0].clone()]
        );
        assert!(tools.shutdown().await.is_empty());
    }

    #[tokio::test]
    async fn transcript_and_terminal_index_failures_preserve_result_and_emit_single_diagnostic_with_sub_id()
     {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(dir.0.join("home"));

        let step = Arc::new(AtomicUsize::new(0));
        let step_runner = step.clone();
        let runner_paths = Paths::from_root(paths.root());
        let runner_cwd = cwd.clone();
        let parent_for_runner = Arc::new(Mutex::new(String::new()));
        let parent_cell = parent_for_runner.clone();

        let runner = Arc::new(FnRunner(move |job: Job| {
            let n = step_runner.fetch_add(1, Ordering::SeqCst);
            let paths = Paths::from_root(runner_paths.root());
            let cwd = runner_cwd.clone();
            let parent_id = parent_cell.lock().unwrap().clone();
            Box::pin(async move {
                if n == 0 {
                    let sub_dir = paths
                        .subagent_session_dir(&cwd, &parent_id, &job.id)
                        .unwrap();
                    std::fs::create_dir_all(sub_dir.join("transcript.jsonl")).unwrap();
                    Outcome {
                        result: Ok(RunResult {
                            summary: "summary survives transcript err".into(),
                            session: make_child_session(
                                &job.id,
                                &job.policy.cwd(),
                                "summary survives transcript err",
                            ),
                        }),
                        warnings: vec![],
                        safe_to_clean: true,
                    }
                } else {
                    let idx = paths.subagents_index(&cwd);
                    std::fs::rename(&idx, idx.with_extension("bak")).unwrap();
                    std::fs::create_dir(&idx).unwrap();
                    Outcome {
                        result: Ok(RunResult {
                            summary: "summary survives index err".into(),
                            session: make_child_session(
                                &job.id,
                                &job.policy.cwd(),
                                "summary survives index err",
                            ),
                        }),
                        warnings: vec![],
                        safe_to_clean: true,
                    }
                }
            })
        }));

        let (manager, policy, tools, parent_id, diagnostics) =
            setup_manager(&cwd, &paths, Preference::Deny, false, 2, runner).await;
        *parent_for_runner.lock().unwrap() = parent_id.clone();
        let ctx = ExecContext::new(policy);

        // 1. Transcript write fails while terminal index succeeds.
        let r1 = manager
            .spawn(
                ctx.clone(),
                req("t-fail", "break transcript", Isolation::None),
            )
            .await
            .unwrap();
        assert_eq!(r1.status, SpawnStatus::Completed);
        assert!(
            r1.output
                .starts_with("[agent: completed] summary survives transcript err"),
            "{}",
            r1.output
        );
        assert_eq!(r1.diagnostics.len(), 1);
        assert!(
            r1.diagnostics[0].starts_with(&format!("subagent {}: transcript:", r1.subagent_id)),
            "{:?}",
            r1.diagnostics
        );
        let listed = manager.list_project(ListFilter::default()).await.unwrap();
        assert_eq!(listed.subagents[0].status, Status::Completed);

        // 2. Terminal index write fails while transcript succeeds.
        let r2 = manager
            .spawn(ctx, req("i-fail", "break terminal index", Isolation::None))
            .await
            .unwrap();
        assert_eq!(r2.status, SpawnStatus::Completed);
        assert!(
            r2.output
                .starts_with("[agent: completed] summary survives index err"),
            "{}",
            r2.output
        );
        assert_eq!(r2.diagnostics.len(), 1);
        assert!(
            r2.diagnostics[0].starts_with(&format!("subagent {}: terminal index:", r2.subagent_id)),
            "{:?}",
            r2.diagnostics
        );
        assert_eq!(
            manager
                .context
                .store
                .last_assistant(&parent_id, &r2.subagent_id)
                .unwrap()
                .as_deref(),
            Some("summary survives index err")
        );

        let emitted = diagnostics.lock().unwrap().clone();
        assert_eq!(
            emitted,
            vec![r1.diagnostics[0].clone(), r2.diagnostics[0].clone()]
        );
        assert!(tools.shutdown().await.is_empty());
    }

    #[tokio::test]
    async fn validation_failure_and_capacity_full_with_worktree_create_zero_worktrees_and_zero_started_events()
     {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        let home = dir.0.join("home");
        std::fs::create_dir_all(&cwd).unwrap();
        init_git_repo(&cwd, &home);
        let paths = Paths::from_root(&home);

        let (entered_tx, mut entered_rx) = mpsc::unbounded_channel();
        let release = Arc::new(Notify::new());
        let rel_runner = release.clone();
        let runner = Arc::new(FnRunner(move |job: Job| {
            let entered_tx = entered_tx.clone();
            let rel = rel_runner.clone();
            Box::pin(async move {
                entered_tx.send(job.id.clone()).unwrap();
                rel.notified().await;
                Outcome {
                    result: Ok(RunResult {
                        summary: "occupier done".into(),
                        session: make_child_session(&job.id, &job.policy.cwd(), "occupier done"),
                    }),
                    warnings: vec![],
                    safe_to_clean: true,
                }
            })
        }));

        let (manager, policy, tools, _, diagnostics) =
            setup_manager(&cwd, &paths, Preference::Yolo, true, 1, runner).await;
        let ctx = ExecContext::new(policy.clone());

        // Validation failures before any slot or worktree allocation.
        let bad_type = SpawnRequest {
            agent_type: "unknown-type".into(),
            ..req("bad-type", "prompt", Isolation::Worktree)
        };
        let res_type = manager.spawn(ctx.clone(), bad_type).await.unwrap();
        assert_eq!(res_type.status, SpawnStatus::Failed);
        assert!(
            res_type
                .output
                .starts_with("[agent: failed reason=spawn_error]")
        );

        let bad_provider = SpawnRequest {
            provider: "unknown-provider".into(),
            ..req("bad-provider", "prompt", Isolation::Worktree)
        };
        let res_prov = manager.spawn(ctx.clone(), bad_provider).await.unwrap();
        assert_eq!(res_prov.status, SpawnStatus::Failed);
        assert!(
            res_prov
                .output
                .starts_with("[agent: failed reason=spawn_error]")
        );

        policy.set_workflow(Workflow::PlanAnalyze);
        let plan_wt = SpawnRequest {
            agent_type: "explore".into(),
            ..req("plan-wt", "prompt", Isolation::Worktree)
        };
        let err_plan = manager.spawn(ctx.clone(), plan_wt).await.unwrap_err();
        assert!(err_plan.is_denied());
        policy.set_workflow(Workflow::None);

        let worktrees = manager.context.worktrees.as_ref().unwrap();
        assert!(worktrees.list().is_empty());
        assert!(!paths.project_worktrees(&cwd).exists());
        assert!(!paths.subagents_index(&cwd).exists());

        // Occupy the sole capacity slot (without worktree) and verify concurrent Worktree request fails early.
        let active = tokio::spawn({
            let manager = manager.clone();
            let ctx = ctx.clone();
            async move {
                manager
                    .spawn(ctx, req("occupy", "hold slot", Isolation::None))
                    .await
                    .unwrap()
            }
        });
        let occupier_id = tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .unwrap()
            .unwrap();

        let full = manager
            .spawn(ctx, req("overflow", "should reject", Isolation::Worktree))
            .await
            .unwrap();
        assert_eq!(full.status, SpawnStatus::Failed);
        assert!(
            full.output
                .starts_with("[agent: failed reason=too_many_subagents]"),
            "{}",
            full.output
        );
        assert!(worktrees.list().is_empty());
        assert!(!paths.project_worktrees(&cwd).exists());
        let raw_before = std::fs::read_to_string(paths.subagents_index(&cwd)).unwrap();
        let started_before: Vec<_> = raw_before
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .collect();
        assert_eq!(started_before.len(), 1);
        assert_eq!(started_before[0]["sub_sid"], occupier_id);

        release.notify_one();
        let ok = active.await.unwrap();
        assert_eq!(ok.status, SpawnStatus::Completed);
        assert!(diagnostics.lock().unwrap().is_empty());
        assert!(tools.shutdown().await.is_empty());
    }

    #[tokio::test]
    async fn dropping_direct_spawn_future_cancels_runner_and_clears_active_count() {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        let home = dir.0.join("home");
        std::fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(&home);

        let (entered_tx, mut entered_rx) = mpsc::unbounded_channel();
        let (cancelled_tx, mut cancelled_rx) = mpsc::unbounded_channel();
        let runner = Arc::new(FnRunner(move |job: Job| {
            let entered_tx = entered_tx.clone();
            let cancelled_tx = cancelled_tx.clone();
            Box::pin(async move {
                entered_tx.send(job.id.clone()).unwrap();
                job.cancel.cancelled().await;
                let _ = cancelled_tx.send(job.id.clone());
                Outcome {
                    result: Err(Failure::Canceled),
                    warnings: vec![],
                    safe_to_clean: true,
                }
            })
        }));

        let (manager, policy, tools, _, _) =
            setup_manager(&cwd, &paths, Preference::Yolo, false, 1, runner).await;
        let ctx = ExecContext::new(policy);

        let handle = tokio::spawn({
            let manager = manager.clone();
            let ctx = ctx.clone();
            async move {
                manager
                    .spawn(
                        ctx,
                        req("drop-direct", "block until dropped", Isolation::None),
                    )
                    .await
            }
        });

        let child_id = tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(manager.active_count(), 1);

        handle.abort();
        assert!(handle.await.unwrap_err().is_cancelled());

        let observed = tokio::time::timeout(Duration::from_secs(5), cancelled_rx.recv())
            .await
            .expect("dropping direct spawn future must cancel child runner")
            .unwrap();
        assert_eq!(observed, child_id);
        assert_eq!(
            manager.active_count(),
            0,
            "dropping direct spawn future must remove entry from active map"
        );
        assert!(tools.shutdown().await.is_empty());
    }
}
