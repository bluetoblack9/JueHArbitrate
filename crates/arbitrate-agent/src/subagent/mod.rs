//! Per-session foreground/background delegation, continuation, notifications, and recovery.
mod notifier;
mod runner;

pub use notifier::{BackgroundNotice, Notifier};

use crate::Lane;
use arbitrate_core::{cache::Tracker, types::Message};
use arbitrate_state::{
    session::{Session, SessionLock, Store, validate_id},
    subagents::{
        Event, ListFilter, ListOutcome, OrphanOutcome, Status, Subagent, SubagentStore, Tokens,
    },
};
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource, ExecContext},
    permission::{PermissionError, Policy, Workflow},
    registry::ToolError,
    spawner::{
        AgentSpawner, Isolation, ResolveError, ResolvedTemplate, SpawnFuture, SpawnRequest,
        SpawnResult, SpawnStatus, Templates, format_background_done, format_background_failed,
        format_background_lost, format_background_resumed, format_background_started,
        format_completed, format_continued, format_failed,
    },
    tools::{SessionTools, memorytool::ClockFn, worktree::IsolationWorktree},
    worktree::{self, Cleanup},
};
pub(crate) use runner::{LiveLane, Production};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock, RwLock, Weak},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot, watch};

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
    pub on_wake: Arc<dyn Fn() + Send + Sync>,
}

struct Lifecycle {
    session_cancel: Option<Arc<CancelSource>>,
    closed: bool,
    draining: bool,
    generation: u64,
    in_flight_bg_total: usize,
    in_flight_bg_by_parent: HashMap<String, usize>,
    retained_locks: HashMap<String, Vec<SessionLock>>,
    in_flight_notified: usize,
    pending: Vec<BackgroundNotice>,
}

struct Inner {
    context: Context,
    parent: OnceLock<Weak<SessionTools>>,
    capacity: Arc<Semaphore>,
    active: Mutex<HashMap<String, Running>>,
    runner: Arc<dyn Runner>,
    lifecycle: Mutex<Lifecycle>,
    bg_tx: watch::Sender<usize>,
    notified_tx: watch::Sender<usize>,
}

pub struct Manager {
    inner: Arc<Inner>,
}

/// Keeps admission closed while the host delivers SessionEnd and replaces the
/// parent identity, policy and tracker. No mutex is held across the hook.
pub(crate) struct SessionReset(Arc<Inner>);

impl Drop for SessionReset {
    fn drop(&mut self) {
        let mut lc = self.0.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if !lc.closed && lc.session_cancel.is_some() {
            lc.session_cancel = Some(Arc::new(CancelSource::new().0));
        }
        lc.draining = false;
    }
}

struct BgFlightGuard {
    inner: Arc<Inner>,
    parent_sid: String,
}

impl Drop for BgFlightGuard {
    fn drop(&mut self) {
        let mut released_locks = Vec::new();
        {
            let mut lc = self
                .inner
                .lifecycle
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let remove_parent = match lc.in_flight_bg_by_parent.get_mut(&self.parent_sid) {
                Some(count) => {
                    *count = count.saturating_sub(1);
                    *count == 0
                }
                None => false,
            };
            if remove_parent {
                lc.in_flight_bg_by_parent.remove(&self.parent_sid);
                if let Some(locks) = lc.retained_locks.remove(&self.parent_sid) {
                    released_locks = locks;
                }
            }
        }
        drop(released_locks);
        // A drain waiter must not observe zero until the old D08 lock is released.
        let mut lc = self
            .inner
            .lifecycle
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        lc.in_flight_bg_total -= 1;
        self.inner.bg_tx.send_replace(lc.in_flight_bg_total);
    }
}

struct NotifiedFlightGuard {
    inner: Arc<Inner>,
}

impl Drop for NotifiedFlightGuard {
    fn drop(&mut self) {
        let mut lc = self
            .inner
            .lifecycle
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        lc.in_flight_notified = lc.in_flight_notified.saturating_sub(1);
        self.inner.notified_tx.send_replace(lc.in_flight_notified);
    }
}

struct ActiveGuard {
    inner: Arc<Inner>,
    id: String,
    cancel: Arc<CancelSource>,
    armed: bool,
}

impl ActiveGuard {
    fn disarm(mut self) -> bool {
        self.armed = false;
        self.inner
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id)
            .is_some_and(|task| task.killed)
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if self.armed {
            self.cancel.cancel();
            self.inner
                .active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.id);
        }
    }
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
    initial_history: Vec<Message>,
    autopilot: bool,
}

pub(crate) struct ForegroundResult {
    pub spawn: SpawnResult,
    pub summary: String,
    pub tokens: Tokens,
    pub tree: Option<IsolationWorktree>,
    pub stopped: bool,
}

impl ForegroundResult {
    fn failed(id: &str, reason: &str, hint: &str) -> Self {
        Self {
            summary: hint.to_owned(),
            ..failed(id, reason, hint).into()
        }
    }
}

impl From<SpawnResult> for ForegroundResult {
    fn from(spawn: SpawnResult) -> Self {
        Self {
            spawn,
            summary: String::new(),
            tokens: Tokens::default(),
            tree: None,
            stopped: true,
        }
    }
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
    fn autopilot_enabled(&self) -> bool {
        false
    }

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

fn status_str(status: Status) -> &'static str {
    match status {
        Status::Active => "active",
        Status::Completed => "completed",
        Status::Failed => "failed",
        Status::Killed => "killed",
        Status::Orphaned => "orphaned",
        Status::Promoted => "promoted",
    }
}

impl Manager {
    pub(crate) fn new(context: Context, runner: Production, limit: usize) -> Self {
        Self::with_runner(context, Arc::new(runner), limit)
    }

    fn with_runner(context: Context, runner: Arc<dyn Runner>, limit: usize) -> Self {
        Self::with_runner_and_cancel(
            context,
            runner,
            limit,
            Some(Arc::new(CancelSource::new().0)),
        )
    }

    fn with_runner_and_cancel(
        context: Context,
        runner: Arc<dyn Runner>,
        limit: usize,
        session_cancel: Option<Arc<CancelSource>>,
    ) -> Self {
        let (bg_tx, _) = watch::channel(0usize);
        let (notified_tx, _) = watch::channel(0usize);
        Self {
            inner: Arc::new(Inner {
                context,
                parent: OnceLock::new(),
                capacity: Arc::new(Semaphore::new(limit)),
                active: Mutex::default(),
                runner,
                lifecycle: Mutex::new(Lifecycle {
                    session_cancel,
                    closed: false,
                    draining: false,
                    generation: 0,
                    in_flight_bg_total: 0,
                    in_flight_bg_by_parent: HashMap::new(),
                    retained_locks: HashMap::new(),
                    in_flight_notified: 0,
                    pending: Vec::new(),
                }),
                bg_tx,
                notified_tx,
            }),
        }
    }

    pub(crate) fn bind(&self, parent: &Arc<SessionTools>) {
        self.inner
            .parent
            .set(Arc::downgrade(parent))
            .expect("one registry per session");
    }

    pub fn active_count(&self) -> usize {
        self.inner.active.lock().unwrap().len()
    }

    pub fn pending_done_count(&self) -> usize {
        let lc = self.inner.lifecycle.lock().unwrap();
        let generation = lc.generation;
        lc.pending
            .iter()
            .filter(|nt| nt.generation == generation)
            .count()
    }

    pub fn pending_notices(&self) -> Vec<BackgroundNotice> {
        let lc = self.inner.lifecycle.lock().unwrap();
        let generation = lc.generation;
        lc.pending
            .iter()
            .filter(|nt| nt.generation == generation)
            .cloned()
            .collect()
    }

    pub fn latest_pending_notice(&self) -> Option<BackgroundNotice> {
        let lc = self.inner.lifecycle.lock().unwrap();
        let generation = lc.generation;
        lc.pending
            .iter()
            .rev()
            .find(|nt| nt.generation == generation)
            .cloned()
    }

    pub fn active_parent_id(&self) -> String {
        self.inner.context.active_id.read().unwrap().clone()
    }

    pub fn templates(&self) -> &Templates {
        &self.inner.context.templates
    }

    pub(crate) fn snapshot_pending_for_delivery(&self) -> (u64, Vec<BackgroundNotice>) {
        let lc = self.inner.lifecycle.lock().unwrap();
        let generation = lc.generation;
        let notices = lc
            .pending
            .iter()
            .filter(|nt| nt.generation == generation)
            .cloned()
            .collect();
        (generation, notices)
    }

    pub(crate) fn commit_notified(&self, sub_sids: Vec<String>, generation: u64) {
        if sub_sids.is_empty() {
            return;
        }
        let sid_set: HashSet<&str> = sub_sids.iter().map(String::as_str).collect();
        let (removed, guard) = {
            let mut lc = self
                .inner
                .lifecycle
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut removed = Vec::new();
            lc.pending.retain(|nt| {
                if nt.generation == generation && sid_set.contains(nt.sub_sid.as_str()) {
                    removed.push(nt.sub_sid.clone());
                    false
                } else {
                    true
                }
            });
            if removed.is_empty() {
                return;
            }
            lc.in_flight_notified += 1;
            self.inner.notified_tx.send_replace(lc.in_flight_notified);
            (
                removed,
                NotifiedFlightGuard {
                    inner: self.inner.clone(),
                },
            )
        };
        (self.inner.context.on_wake)();

        let store = self.inner.context.store.clone();
        let clock = self.inner.context.clock.clone();
        let on_diagnostic = self.inner.context.on_diagnostic.clone();
        let write_all = move || {
            let _guard = guard;
            let now = (clock)();
            for sid in removed {
                if let Err(err) = store.append_event(&Event::notified(sid.clone(), now)) {
                    (on_diagnostic)(format!("subagent {sid}: notified index: {err}"));
                }
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn_blocking(write_all);
            }
            Err(_) => write_all(),
        }
    }

    pub async fn flush_notified(&self) {
        let mut rx = self.inner.notified_tx.subscribe();
        let _ = rx.wait_for(|&n| n == 0).await;
    }

    pub fn kill(&self, id: &str) -> Result<(), String> {
        let cancel = {
            let mut active = self.inner.active.lock().unwrap();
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
        self.flush_notified().await;
        let store = self.inner.context.store.clone();
        tokio::task::spawn_blocking(move || store.list_project(&filter))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    }

    /// Reconciles dangling `Active` rows against D08 parent session locks.
    pub async fn reconcile_orphans(&self, session_store: &Store) -> Result<OrphanOutcome, String> {
        let own_parent = self.active_parent_id();
        let own = (!own_parent.is_empty()).then_some(own_parent);
        let sub_store = self.inner.context.store.clone();
        let session_store = session_store.clone();
        let now = (self.inner.context.clock)();
        tokio::task::spawn_blocking(move || {
            sub_store.reconcile_orphans(
                own.as_deref(),
                |id| session_store.probe_session_lock(id),
                now,
            )
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
    }

    /// Backfills undelivered terminal background notices for the current parent session on startup.
    /// Must run after [`Self::reconcile_orphans`].
    pub async fn recover_notices(&self) -> Result<usize, String> {
        self.flush_notified().await;
        let start_gen = {
            let lc = self.inner.lifecycle.lock().unwrap();
            if lc.closed || lc.draining {
                return Ok(0);
            }
            lc.generation
        };
        let parent_id = self.active_parent_id();
        if parent_id.is_empty() {
            return Ok(0);
        }
        let store = self.inner.context.store.clone();
        let parent_for_list = parent_id.clone();
        let recovered: Vec<BackgroundNotice> = tokio::task::spawn_blocking(move || {
            let list = store
                .list_project(&ListFilter {
                    parent_sid: Some(parent_for_list),
                    status: None,
                })
                .map_err(|e| e.to_string())?;
            let mut candidates: Vec<Subagent> = list
                .subagents
                .into_iter()
                .filter(|s| {
                    s.background
                        && !s.notified
                        && matches!(
                            s.status,
                            Status::Completed | Status::Failed | Status::Orphaned
                        )
                })
                .collect();
            candidates.sort_by_key(|s| s.ended_at.unwrap_or(0));
            let mut notices = Vec::with_capacity(candidates.len());
            for s in candidates {
                let (status, summary) = match s.status {
                    Status::Completed => {
                        let total_tokens = s
                            .tokens
                            .map(|t| t.prompt.saturating_add(t.completion))
                            .unwrap_or(0);
                        match store.last_assistant(&s.parent_sid, &s.sub_sid) {
                            Ok(Some(body)) if !body.trim().is_empty() => (
                                "completed".to_owned(),
                                format_background_resumed(
                                    &s.sub_sid,
                                    s.resumed_from.as_deref(),
                                    &body,
                                    total_tokens,
                                ),
                            ),
                            _ => (
                                "completed".to_owned(),
                                format_background_lost(&s.sub_sid, "completed", &s.description),
                            ),
                        }
                    }
                    Status::Failed => (
                        "failed".to_owned(),
                        format_background_failed(
                            &s.sub_sid,
                            s.reason.as_deref().unwrap_or("spawn_error"),
                            "terminal state found on resume; failed runs backfill status only",
                        ),
                    ),
                    Status::Orphaned => (
                        "orphaned".to_owned(),
                        format_background_lost(&s.sub_sid, "orphaned", &s.description),
                    ),
                    _ => unreachable!(),
                };
                notices.push(BackgroundNotice {
                    sub_sid: s.sub_sid,
                    parent_sid: s.parent_sid,
                    generation: 0,
                    description: s.description,
                    status,
                    summary,
                });
            }
            Ok::<_, String>(notices)
        })
        .await
        .map_err(|e| e.to_string())??;

        let added = {
            let mut lc = self.inner.lifecycle.lock().unwrap();
            if lc.closed || lc.draining || lc.generation != start_gen {
                return Ok(0);
            }
            let generation = lc.generation;
            let mut added = 0usize;
            for mut nt in recovered {
                if lc.pending.iter().any(|existing| {
                    existing.generation == generation && existing.sub_sid == nt.sub_sid
                }) {
                    continue;
                }
                nt.generation = generation;
                lc.pending.push(nt);
                added += 1;
            }
            added
        };
        if added > 0 {
            (self.inner.context.on_wake)();
        }
        Ok(added)
    }

    /// Retains a previous parent session's D08 OS lock across `/compact` or `/branch`
    /// while that parent still has in-flight background children writing to `subagents.jsonl`.
    pub(crate) fn retain_parent_lock(&self, parent_sid: String, lock: SessionLock) {
        let mut drop_now = Some(lock);
        {
            let mut lc = self.inner.lifecycle.lock().unwrap();
            let active_for_parent = lc
                .in_flight_bg_by_parent
                .get(&parent_sid)
                .copied()
                .unwrap_or(0);
            if !lc.closed && active_for_parent > 0 {
                lc.retained_locks
                    .entry(parent_sid)
                    .or_default()
                    .push(drop_now.take().unwrap());
            }
        }
        drop(drop_now);
    }

    /// Three-phase `/clear` / `/new` reset at the point of no return:
    /// cancels & drains running background children, flushes committed `notified` writes,
    /// discards undelivered old-generation notices without writing `Event::notified`,
    /// and rotates `session_cancel` only if `!closed && session_cancel.is_some()`.
    pub(crate) async fn reset_for_new_session(&self) -> SessionReset {
        let (already_closed, old_cancel) = {
            let mut lc = self.inner.lifecycle.lock().unwrap();
            if lc.closed {
                (true, None)
            } else {
                lc.draining = true;
                lc.generation = lc.generation.saturating_add(1);
                lc.pending.clear();
                (false, lc.session_cancel.clone())
            }
        };
        if already_closed {
            self.await_bg_drain().await;
            self.flush_notified().await;
            return SessionReset(self.inner.clone());
        }
        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }
        self.cancel_all_active_without_killed();
        (self.inner.context.on_wake)();

        self.await_bg_drain().await;
        self.flush_notified().await;

        let released_locks = {
            let mut lc = self.inner.lifecycle.lock().unwrap();
            let locks = std::mem::take(&mut lc.retained_locks);
            lc.pending.clear();
            locks
        };
        drop(released_locks);
        (self.inner.context.on_wake)();
        SessionReset(self.inner.clone())
    }

    /// Cancels all running sync/background children without setting `killed`, awaits all
    /// background terminal writes and committed `notified` writes, and releases retained locks.
    /// Teardown diagnostics are delivered once through `on_diagnostic`.
    pub async fn shutdown(&self) {
        let old_cancel = {
            let mut lc = self.inner.lifecycle.lock().unwrap();
            lc.closed = true;
            lc.pending.clear();
            lc.session_cancel.clone()
        };
        if let Some(cancel) = old_cancel {
            cancel.cancel();
        }
        self.cancel_all_active_without_killed();
        self.await_bg_drain().await;
        self.flush_notified().await;
        let released_locks = {
            let mut lc = self.inner.lifecycle.lock().unwrap();
            lc.pending.clear();
            std::mem::take(&mut lc.retained_locks)
        };
        drop(released_locks);
    }

    async fn await_bg_drain(&self) {
        let mut rx = self.inner.bg_tx.subscribe();
        let _ = rx.wait_for(|&n| n == 0).await;
    }

    fn cancel_all_active_without_killed(&self) {
        let cancels: Vec<Arc<CancelSource>> = self
            .inner
            .active
            .lock()
            .unwrap()
            .values()
            .map(|r| r.cancel.clone())
            .collect();
        for cancel in cancels {
            cancel.cancel();
        }
    }

    async fn delegate(
        &self,
        ctx: ExecContext,
        req: SpawnRequest,
    ) -> Result<SpawnResult, ToolError> {
        if self.inner.runner.autopilot_enabled() {
            return Err(ToolError::Execution(
                "ordinary delegation is unavailable in the unattended subagent manager".into(),
            ));
        }
        Ok(self.delegate_inner(ctx, req, false).await?.spawn)
    }

    pub(crate) async fn run_autopilot(
        &self,
        title: &str,
        prompt: &str,
        cancel: CancelSignal,
    ) -> Result<ForegroundResult, ToolError> {
        if !self.inner.runner.autopilot_enabled() {
            return Err(ToolError::Execution(
                "autopilot requires an unattended subagent manager".into(),
            ));
        }
        let ctx = ExecContext::with_cancel(self.inner.context.policy.clone(), cancel);
        let request = SpawnRequest {
            description: title.to_owned(),
            prompt: prompt.to_owned(),
            agent_type: "general-purpose".into(),
            isolation: Isolation::Worktree,
            ..Default::default()
        };
        self.delegate_inner(ctx, request, true).await
    }

    pub(crate) fn diagnostic(&self, message: String) {
        (self.inner.context.on_diagnostic)(message);
    }

    pub(crate) fn now(&self) -> i64 {
        (self.inner.context.clock)()
    }

    async fn delegate_inner(
        &self,
        ctx: ExecContext,
        req: SpawnRequest,
        autopilot: bool,
    ) -> Result<ForegroundResult, ToolError> {
        let c = &self.inner.context;
        if !Arc::ptr_eq(ctx.policy(), &c.policy) {
            return Err(ToolError::Execution("agent: invalid parent policy".into()));
        }
        if ctx.workflow() == Workflow::PlanAnalyze && req.isolation == Isolation::Worktree {
            return Err(PermissionError::denied(
                "plan analysis only permits analysis agents without worktree isolation",
            )
            .into());
        }
        if req.background && req.isolation == Isolation::Worktree {
            return Ok(ForegroundResult::failed(
                "",
                "spawn_error",
                "run_in_background with isolation=\"worktree\" is not supported yet; run foreground for worktree isolation or omit isolation for background execution",
            ));
        }
        let requested_generation = if req.background {
            let lc = self.inner.lifecycle.lock().unwrap();
            if lc.closed || lc.draining {
                return Ok(ForegroundResult::failed(
                    "",
                    "spawn_error",
                    "subagent manager is shutting down",
                ));
            }
            if lc.session_cancel.is_none() {
                return Ok(ForegroundResult::failed(
                    "",
                    "spawn_error",
                    "background spawn/continuation unavailable: session cancel not wired by host",
                ));
            }
            Some(lc.generation)
        } else if autopilot {
            let lc = self.inner.lifecycle.lock().unwrap();
            if lc.closed || lc.draining {
                return Ok(ForegroundResult::failed(
                    "",
                    "spawn_error",
                    "subagent manager is shutting down",
                ));
            }
            None
        } else {
            None
        };
        let parent = self
            .inner
            .parent
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| ToolError::Execution("agent: parent unavailable".into()))?;
        let parent_tool_names = parent.registry().names();

        let (req, template, resumed_from, initial_history) = if req.session_id.is_empty() {
            let template = match c.templates.resolve(&ctx, &req, &parent_tool_names) {
                Ok(t) => t,
                Err(ResolveError::Tool(e)) => return Err(e),
                Err(ResolveError::Failure { reason, hint }) => {
                    return Ok(ForegroundResult::failed("", reason, &hint));
                }
            };
            (req, template, None, Vec::new())
        } else {
            match self
                .prepare_continuation(&ctx, req, &parent_tool_names)
                .await?
            {
                Ok(prepared) => prepared,
                Err(fail) => return Ok(fail.into()),
            }
        };

        let parent_id = c.active_id.read().unwrap().clone();
        if validate_id(&parent_id).is_err() {
            return Ok(ForegroundResult::failed(
                "",
                "spawn_error",
                "no active parent session",
            ));
        }
        if !req.background && ctx.is_cancelled() {
            return Ok(ForegroundResult::failed(
                "",
                "canceled",
                "parent turn cancelled",
            ));
        }
        let Ok(permit) = self.inner.capacity.clone().try_acquire_owned() else {
            return Ok(ForegroundResult::failed(
                "",
                "too_many_subagents",
                "retry after one completes",
            ));
        };

        if let Some(generation) = requested_generation {
            return Ok(self
                .delegate_background(
                    req,
                    template,
                    parent,
                    generation,
                    resumed_from,
                    initial_history,
                    permit,
                )
                .await
                .into());
        }

        let tree = match req.isolation {
            Isolation::None => None,
            Isolation::Worktree => {
                let Some(mgr) = &c.worktrees else {
                    return Ok(ForegroundResult::failed(
                        "",
                        "spawn_error",
                        "worktree manager unavailable",
                    ));
                };
                match IsolationWorktree::create(mgr.clone(), &ctx).await {
                    Ok(t) => Some(t),
                    Err(ToolError::Execution(e)) => {
                        return Ok(ForegroundResult::failed("", "spawn_error", &e));
                    }
                    Err(ToolError::Cancelled(error)) if autopilot => {
                        self.diagnostic(format!(
                            "autopilot: worktree creation interrupted: {error}"
                        ));
                        return Ok(ForegroundResult::failed("", "canceled", &error));
                    }
                    Err(ToolError::Cancelled(_)) => {
                        return Ok(ForegroundResult::failed(
                            "",
                            "canceled",
                            "parent turn cancelled",
                        ));
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        let path = tree.as_ref().map(|t| t.path().to_owned());
        let mut result = self
            .start_sync(
                &ctx,
                req,
                template,
                parent,
                parent_id,
                path,
                resumed_from,
                initial_history,
                autopilot,
            )
            .await;
        if let Some(tree) = tree {
            let path = tree.path().display().to_string();
            let branch = tree.branch().to_owned();
            if autopilot {
                if !result.stopped {
                    result.spawn.diagnostics.push(format!("subagent {}: could not confirm child shutdown (path={path} branch={branch})", result.spawn.subagent_id));
                }
                result.tree = Some(tree);
            } else {
                let cleanup = if result.stopped {
                    tree.settle().await
                } else {
                    Err("could not confirm child shutdown".into())
                };
                match cleanup {
                    Ok(Cleanup::Cleaned) => {}
                    Ok(Cleanup::Kept { changes, .. }) => result.spawn.output.push_str(&format!(
                        "\n— worktree: {path} (branch {branch}, {changes} changes)"
                    )),
                    Ok(Cleanup::Discarded { .. }) => unreachable!("keep never discards"),
                    Err(e) => {
                        result.spawn.output.push_str(&format!(
                            "\n— worktree cleanup error: {e} (path={path} branch={branch})"
                        ));
                        let label = if result.spawn.subagent_id.is_empty() {
                            format!(
                                "subagent: worktree cleanup error: {e} (path={path} branch={branch})"
                            )
                        } else {
                            format!(
                                "subagent {}: worktree cleanup error: {e} (path={path} branch={branch})",
                                result.spawn.subagent_id
                            )
                        };
                        result.spawn.diagnostics.push(label);
                    }
                }
            }
        }
        drop(permit);
        for diagnostic in &result.spawn.diagnostics {
            (c.on_diagnostic)(diagnostic.clone());
        }
        Ok(result)
    }

    async fn prepare_continuation(
        &self,
        ctx: &ExecContext,
        req: SpawnRequest,
        parent_tool_names: &[String],
    ) -> Result<
        Result<(SpawnRequest, ResolvedTemplate, Option<String>, Vec<Message>), SpawnResult>,
        ToolError,
    > {
        let query = req.session_id.trim().to_owned();
        if query.is_empty() {
            return Ok(Err(failed(
                "",
                "unknown_session",
                "session_id is required to continue a subagent",
            )));
        }
        if req.prompt.is_empty() || req.description.is_empty() {
            return Ok(Err(failed(
                "",
                "spawn_error",
                "continuation requires non-empty description and prompt",
            )));
        }

        let store = self.inner.context.store.clone();
        let list =
            match tokio::task::spawn_blocking(move || store.list_project(&ListFilter::default()))
                .await
            {
                Ok(Ok(list)) => list,
                Ok(Err(err)) => {
                    return Ok(Err(failed(
                        "",
                        "spawn_error",
                        &format!("read index: {err}"),
                    )));
                }
                Err(err) => return Ok(Err(failed("", "spawn_error", &err.to_string()))),
            };

        let rec = if let Some(exact) = list.subagents.iter().find(|s| s.sub_sid == query) {
            exact.clone()
        } else {
            let suffix = format!("-{query}");
            let matches: Vec<&Subagent> = list
                .subagents
                .iter()
                .filter(|s| s.sub_sid.ends_with(&suffix))
                .collect();
            match matches.as_slice() {
                [] => {
                    return Ok(Err(failed(
                        "",
                        "unknown_session",
                        &format!("no subagent with sub-sid {query:?} in this project"),
                    )));
                }
                [only] => (*only).clone(),
                many => {
                    let ids: Vec<&str> = many.iter().map(|s| s.sub_sid.as_str()).collect();
                    return Ok(Err(failed(
                        "",
                        "unknown_session",
                        &format!(
                            "sub-sid {query:?} is ambiguous ({} matches: {}) — pass the full sub-sid",
                            many.len(),
                            ids.join(", ")
                        ),
                    )));
                }
            }
        };

        match rec.status {
            Status::Active => {
                return Ok(Err(failed(
                    "",
                    "session_active",
                    &format!(
                        "sub-sid {:?} is still running — wait for it to finish or kill it via /agents, then continue",
                        rec.sub_sid
                    ),
                )));
            }
            Status::Promoted => {
                return Ok(Err(failed(
                    "",
                    "unknown_session",
                    &format!(
                        "sub-sid {:?} was promoted to a top-level session — resume that session instead of continuing the subagent",
                        rec.sub_sid
                    ),
                )));
            }
            Status::Completed => {}
            Status::Failed | Status::Killed | Status::Orphaned => {
                // The transcript is published before the terminal event. A crash
                // can leave it on disk without a committed successful run.
                let path = self
                    .inner
                    .context
                    .store
                    .transcript_path(&rec.parent_sid, &rec.sub_sid)
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|err| err.to_string());
                return Ok(Err(failed(
                    "",
                    "unknown_session",
                    &format!(
                        "sub-sid {:?} (status={}) has no resumable transcript: {path}",
                        rec.sub_sid,
                        status_str(rec.status)
                    ),
                )));
            }
        }

        // Continuation ignores caller subagent_type and always resolves prior rec.agent_type.
        let mut resolved_req = req;
        resolved_req.agent_type = rec.agent_type.clone();
        let template =
            match self
                .inner
                .context
                .templates
                .resolve(ctx, &resolved_req, parent_tool_names)
            {
                Ok(t) => t,
                Err(ResolveError::Tool(e)) => return Err(e),
                Err(ResolveError::Failure { reason, hint }) => {
                    return Ok(Err(failed("", reason, &hint)));
                }
            };

        let store = self.inner.context.store.clone();
        let rec_parent = rec.parent_sid.clone();
        let rec_sub = rec.sub_sid.clone();
        let loaded =
            tokio::task::spawn_blocking(move || store.load_transcript(&rec_parent, &rec_sub)).await;
        let prior = match loaded {
            Ok(Ok(session)) => session,
            Ok(Err(err)) => {
                return Ok(Err(failed(
                    "",
                    "unknown_session",
                    &format!(
                        "sub-sid {:?} (status={}) has no resumable transcript: {err}",
                        rec.sub_sid,
                        status_str(rec.status)
                    ),
                )));
            }
            Err(err) => return Ok(Err(failed("", "spawn_error", &err.to_string()))),
        };

        Ok(Ok((
            resolved_req,
            template,
            Some(rec.sub_sid),
            prior.messages,
        )))
    }

    #[allow(clippy::too_many_arguments)]
    async fn delegate_background(
        &self,
        request: SpawnRequest,
        template: ResolvedTemplate,
        tools: Arc<SessionTools>,
        generation: u64,
        resumed_from: Option<String>,
        initial_history: Vec<Message>,
        permit: OwnedSemaphorePermit,
    ) -> SpawnResult {
        let c = &self.inner.context;
        let cwd = c.policy.cwd();
        let policy = match c.policy.spawn(cwd, template.restriction) {
            Ok(policy) => Arc::new(policy),
            Err(e) => return failed("", "spawn_error", &e.to_string()),
        };

        let (parent, bg_guard) = {
            let mut lc = self.inner.lifecycle.lock().unwrap();
            if lc.closed || lc.draining || lc.generation != generation {
                return failed("", "spawn_error", "subagent manager is shutting down");
            }
            if lc.session_cancel.is_none() {
                return failed(
                    "",
                    "spawn_error",
                    "background spawn/continuation unavailable: session cancel not wired by host",
                );
            }
            // Read the current parent under the same lock as retain_parent_lock.
            // A fork either retains this parent's lock or publishes its successor first.
            let parent = self.active_parent_id();
            if validate_id(&parent).is_err() {
                return failed("", "spawn_error", "no active parent session");
            }
            lc.in_flight_bg_total += 1;
            *lc.in_flight_bg_by_parent.entry(parent.clone()).or_insert(0) += 1;
            self.inner.bg_tx.send_replace(lc.in_flight_bg_total);
            (
                parent.clone(),
                BgFlightGuard {
                    inner: self.inner.clone(),
                    parent_sid: parent,
                },
            )
        };

        let inner = self.inner.clone();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            // Rebind so unwind drop order releases `permit` before `bg_guard` wakes drainers.
            let bg_guard = bg_guard;
            let permit = permit;
            let started = (inner.context.clock)();
            let store = inner.context.store.clone();
            let name = template.name.clone();
            let description = request.description.clone();
            let parent_turn = request.parent_turn as u64;
            let p = parent.clone();
            let resumed = resumed_from.clone();
            let opened = tokio::task::spawn_blocking(move || {
                let id = match store.allocate(&p, started) {
                    Ok(id) => id,
                    Err(e) => return Err(failed("", "spawn_error", &e.to_string())),
                };
                let event =
                    Event::started(id.clone(), started, p, parent_turn, name, description, None)
                        .with_background(true)
                        .with_resumed_from(resumed);
                store
                    .append_event(&event)
                    .map_err(|e| failed(&id, "spawn_error", &format!("write index: {e}")))?;
                Ok(id)
            })
            .await;

            let id = match opened {
                Ok(Ok(id)) => id,
                Ok(Err(err)) => {
                    let _ = tx.send(err);
                    drop(permit);
                    drop(bg_guard);
                    return;
                }
                Err(err) => {
                    let _ = tx.send(failed("", "spawn_error", &err.to_string()));
                    drop(permit);
                    drop(bg_guard);
                    return;
                }
            };

            let tracker = Arc::new(Tracker::new());
            let (source, cancel) = CancelSource::new();
            let source = Arc::new(source);
            let session_sig = {
                let lc = inner.lifecycle.lock().unwrap();
                if lc.closed || lc.draining || lc.generation != generation {
                    None
                } else {
                    lc.session_cancel
                        .as_ref()
                        .map(|s| s.signal())
                        .filter(|sig| !sig.is_cancelled())
                        .inspect(|_| {
                            // Publish registration before reset/shutdown can take its snapshot.
                            inner.context.tracker.adopt_child(&tracker);
                            inner.active.lock().unwrap().insert(
                                id.clone(),
                                Running {
                                    cancel: source.clone(),
                                    killed: false,
                                },
                            );
                        })
                }
            };

            let Some(session_sig) = session_sig else {
                // Raced with shutdown() or reset_for_new_session() after Event::started landed.
                // Do not adopt_child or start runner; settle terminal canceled event before dropping bg_guard.
                let now = (inner.context.clock)();
                let store = inner.context.store.clone();
                let id_for_write = id.clone();
                let write_err = tokio::task::spawn_blocking(move || {
                    store.append_event(&Event::failed(id_for_write, now, "canceled".into()))
                })
                .await;
                match write_err {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        (inner.context.on_diagnostic)(format!("subagent {id}: terminal index: {e}"))
                    }
                    Err(e) => {
                        (inner.context.on_diagnostic)(format!("subagent {id}: terminal index: {e}"))
                    }
                }
                let _ = tx.send(failed(
                    &id,
                    "canceled",
                    "background ctx cancelled (session end or /agents kill)",
                ));
                drop(permit);
                drop(bg_guard);
                return;
            };

            let active_guard = ActiveGuard {
                inner: inner.clone(),
                id: id.clone(),
                cancel: source.clone(),
                armed: true,
            };
            if session_sig.is_cancelled() {
                source.cancel();
            }
            let description_for_notice = request.description.clone();
            let started_result = SpawnResult {
                subagent_id: id.clone(),
                status: SpawnStatus::BackgroundStarted,
                output: format_background_started(&id, &description_for_notice),
                diagnostics: vec![],
            };
            let _ = tx.send(started_result);
            (inner.context.on_wake)();

            let job = Job {
                id: id.clone(),
                started,
                request,
                template,
                policy,
                tools,
                cancel,
                tracker,
                initial_history,
                autopilot: false,
            };
            let runner = inner.runner.clone();
            let mut task = tokio::spawn(async move { runner.run(job).await });
            let outcome = tokio::select! {
                biased;
                () = session_sig.cancelled() => {
                    source.cancel();
                    task.await
                }
                result = &mut task => result,
            };
            let killed = active_guard.disarm();
            let outcome = outcome.unwrap_or_else(|_| Outcome {
                safe_to_clean: false,
                ..Outcome::error("child runner aborted".into())
            });
            let notice = finish_background(
                &inner,
                id,
                parent,
                generation,
                description_for_notice,
                resumed_from.as_deref(),
                killed,
                outcome,
            )
            .await;

            {
                let mut lc = inner.lifecycle.lock().unwrap();
                if !lc.closed && !lc.draining && lc.generation == generation {
                    lc.pending.push(notice);
                }
            }
            (inner.context.on_wake)();
            drop(permit);
            drop(bg_guard);
        });

        rx.await
            .unwrap_or_else(|_| failed("", "spawn_error", "background handshake aborted"))
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_sync(
        &self,
        ctx: &ExecContext,
        request: SpawnRequest,
        template: ResolvedTemplate,
        tools: Arc<SessionTools>,
        parent: String,
        path: Option<PathBuf>,
        resumed_from: Option<String>,
        initial_history: Vec<Message>,
        autopilot: bool,
    ) -> ForegroundResult {
        let c = &self.inner.context;
        if ctx.is_cancelled() {
            return ForegroundResult::failed("", "canceled", "parent turn cancelled");
        }
        let Some(cwd) = path
            .clone()
            .or_else(|| (!autopilot).then(|| c.policy.cwd()))
        else {
            return ForegroundResult::failed(
                "",
                "spawn_error",
                "autopilot requires an owned worktree",
            );
        };
        let policy = if autopilot {
            c.policy.spawn_confined(cwd, template.restriction)
        } else {
            c.policy.spawn(cwd, template.restriction)
        };
        let policy = match policy {
            Ok(policy) => Arc::new(policy),
            Err(e) => return ForegroundResult::failed("", "spawn_error", &e.to_string()),
        };
        let started = (c.clock)();
        let store = c.store.clone();
        let name = template.name.clone();
        let description = request.description.clone();
        let parent_turn = request.parent_turn as u64;
        let p = parent.clone();
        let resumed = resumed_from.clone();
        let opened = tokio::task::spawn_blocking(move || {
            let id = store
                .allocate(&p, started)
                .map_err(|e| (String::new(), e.to_string()))?;
            let event =
                Event::started(id.clone(), started, p, parent_turn, name, description, path)
                    .with_resumed_from(resumed);
            store
                .append_event(&event)
                .map_err(|e| (id.clone(), format!("write index: {e}")))?;
            Ok(id)
        })
        .await;
        let id = match opened {
            Ok(Ok(id)) => id,
            Ok(Err((id, error))) => return ForegroundResult::failed(&id, "spawn_error", &error),
            Err(e) => return ForegroundResult::failed("", "spawn_error", &e.to_string()),
        };
        let tracker = Arc::new(Tracker::new());
        c.tracker.adopt_child(&tracker);

        let (source, cancel) = CancelSource::new();
        let source = Arc::new(source);
        self.inner.active.lock().unwrap().insert(
            id.clone(),
            Running {
                cancel: source.clone(),
                killed: false,
            },
        );
        let guard = ActiveGuard {
            inner: self.inner.clone(),
            id: id.clone(),
            cancel: source.clone(),
            armed: true,
        };
        (c.on_wake)();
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
            initial_history,
            autopilot,
        };
        let runner = self.inner.runner.clone();
        let mut task = tokio::spawn(async move { runner.run(job).await });
        let outcome = tokio::select! {
            result = &mut task => result,
            () = ctx.cancelled() => { source.cancel(); task.await }
        };
        let killed = guard.disarm();
        (c.on_wake)();
        let outcome = outcome.unwrap_or_else(|_| Outcome {
            safe_to_clean: false,
            ..Outcome::error("child runner aborted".into())
        });
        self.finish_sync(id, parent, resumed_from.as_deref(), killed, outcome)
            .await
    }

    async fn finish_sync(
        &self,
        id: String,
        parent: String,
        resumed_from: Option<&str>,
        killed: bool,
        outcome: Outcome,
    ) -> ForegroundResult {
        let now = (self.inner.context.clock)();
        let stopped = outcome.safe_to_clean;
        let mut diagnostics = outcome.warnings;
        let (mut result, event, transcript) = match outcome.result {
            Ok(run) if !run.summary.is_empty() => {
                let usage = run.session.usage;
                let tokens = Tokens {
                    prompt: usage.prompt_tokens.max(0) as u64,
                    completion: usage.completion_tokens.max(0) as u64,
                    cache_hit: usage.prompt_cache_hit_tokens.max(0) as u64,
                };
                let total_tokens = usage.prompt_tokens.saturating_add(usage.completion_tokens);
                let output = match resumed_from.filter(|s| !s.is_empty()) {
                    Some(from) => format_continued(
                        &id,
                        from,
                        &run.summary,
                        run.session.turns as usize,
                        total_tokens,
                    ),
                    None => format_completed(
                        &id,
                        &run.summary,
                        run.session.turns as usize,
                        total_tokens,
                    ),
                };
                (
                    ForegroundResult {
                        spawn: SpawnResult {
                            subagent_id: id.clone(),
                            status: SpawnStatus::Completed,
                            output,
                            diagnostics: vec![],
                        },
                        summary: run.summary,
                        tokens,
                        tree: None,
                        stopped,
                    },
                    Event::completed(id.clone(), now, tokens),
                    Some(run.session),
                )
            }
            _ if killed => (
                ForegroundResult::failed(&id, "killed", "terminated by user"),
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
                    ForegroundResult::failed(&id, reason, &hint),
                    Event::failed(id.clone(), now, reason.into()),
                    None,
                )
            }
        };
        let store = self.inner.context.store.clone();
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
        result.stopped = stopped;
        result.spawn.diagnostics = diagnostics
            .into_iter()
            .map(|d| format!("subagent {id}: {d}"))
            .collect();
        result
    }
}

#[allow(clippy::too_many_arguments)]
async fn finish_background(
    inner: &Arc<Inner>,
    id: String,
    parent: String,
    generation: u64,
    description: String,
    resumed_from: Option<&str>,
    killed: bool,
    outcome: Outcome,
) -> BackgroundNotice {
    let now = (inner.context.clock)();
    let mut diagnostics = outcome.warnings;
    let (status, summary, event, transcript) = match outcome.result {
        Ok(run) if !run.summary.is_empty() => {
            let usage = run.session.usage;
            let tokens = Tokens {
                prompt: usage.prompt_tokens.max(0) as u64,
                completion: usage.completion_tokens.max(0) as u64,
                cache_hit: usage.prompt_cache_hit_tokens.max(0) as u64,
            };
            let total_tokens = usage.prompt_tokens.saturating_add(usage.completion_tokens);
            let output = format_background_done(
                &id,
                resumed_from,
                &run.summary,
                run.session.turns as usize,
                total_tokens,
            );
            (
                "completed".to_owned(),
                output,
                Event::completed(id.clone(), now, tokens),
                Some(run.session),
            )
        }
        _ if killed => (
            "killed".to_owned(),
            format_background_failed(&id, "killed", "terminated by user via /agents kill"),
            Event::killed(id.clone(), now),
            None,
        ),
        other => {
            let (reason, hint) = match other {
                Err(Failure::Canceled) => (
                    "canceled",
                    "background ctx cancelled (session end or /agents kill)".to_string(),
                ),
                Err(Failure::Timeout) => ("timeout", "deadline exceeded".to_string()),
                Err(Failure::Error(e)) => ("spawn_error", e),
                Ok(_) => ("spawn_error", "empty child summary".to_string()),
            };
            (
                "failed".to_owned(),
                format_background_failed(&id, reason, &hint),
                Event::failed(id.clone(), now, reason.into()),
                None,
            )
        }
    };

    let store = inner.context.store.clone();
    let parent_for_write = parent.clone();
    let report = tokio::task::spawn_blocking(move || {
        let mut warnings = Vec::new();
        if let Some(mut session) = transcript
            && let Err(e) = store.save_transcript(&parent_for_write, &mut session, now)
        {
            warnings.push(format!("transcript: {e}"));
        }
        if let Err(e) = store.append_event(&event) {
            warnings.push(format!("terminal index: {e}"));
        }
        warnings
    })
    .await
    .unwrap_or_else(|e| vec![e.to_string()]);
    diagnostics.extend(report);
    for d in diagnostics {
        (inner.context.on_diagnostic)(format!("subagent {id}: {d}"));
    }

    BackgroundNotice {
        sub_sid: id,
        parent_sid: parent,
        generation,
        description,
        status,
        summary,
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
            background: false,
            session_id: String::new(),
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
            on_wake: Arc::new(|| {}),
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
                .inner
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

        let worktrees = manager.inner.context.worktrees.as_ref().unwrap();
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

    fn bg_req(description: &str, prompt: &str) -> SpawnRequest {
        SpawnRequest {
            background: true,
            ..req(description, prompt, Isolation::None)
        }
    }

    fn continue_req(
        session_id: &str,
        description: &str,
        prompt: &str,
        background: bool,
    ) -> SpawnRequest {
        SpawnRequest {
            background,
            session_id: session_id.into(),
            ..req(description, prompt, Isolation::None)
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn setup_manager_custom(
        cwd: &Path,
        paths: &Paths,
        pref: Preference,
        with_worktrees: bool,
        limit: usize,
        runner: Arc<dyn Runner>,
        session_cancel: Option<Arc<CancelSource>>,
        clock: Option<ClockFn>,
        templates: Option<Templates>,
        on_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> (
        Arc<Manager>,
        Arc<Policy>,
        Arc<SessionTools>,
        String,
        Arc<Mutex<Vec<String>>>,
    ) {
        let policy = Arc::new(Policy::new(cwd, pref).unwrap());
        let (_src, cancel) = CancelSource::new();
        let clock_fn: ClockFn = clock.unwrap_or_else(|| Arc::new(|| 1_700_000_000));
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
                clock: clock_fn.clone(),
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
        let templates = templates.unwrap_or_else(|| {
            let mut set = Set::default();
            for def in builtins() {
                set.add(def);
            }
            Templates::new(Arc::new(set))
        });
        let parent_id = generate_id_at(1_700_000_000).unwrap();
        let diagnostics = Arc::new(Mutex::new(Vec::new()));
        let sink = diagnostics.clone();
        let worktrees =
            with_worktrees.then(|| Arc::new(worktree::Manager::new(paths, cwd).unwrap()));
        let context = Context {
            templates,
            store: SubagentStore::new(paths, cwd),
            clock: clock_fn,
            tracker: Arc::new(Tracker::new()),
            policy: policy.clone(),
            active_id: Arc::new(RwLock::new(parent_id.clone())),
            worktrees,
            on_diagnostic: Arc::new(move |msg| sink.lock().unwrap().push(msg)),
            on_wake: on_wake.unwrap_or_else(|| Arc::new(|| {})),
        };
        let manager = Arc::new(Manager::with_runner_and_cancel(
            context,
            runner,
            limit,
            session_cancel,
        ));
        manager.bind(&tools);
        (manager, policy, tools, parent_id, diagnostics)
    }

    fn read_index_lines(path: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn background_spawn_returns_immediately_and_settles_completed_failed_killed() {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(dir.0.join("home"));

        let (bg_entered_tx, mut bg_entered_rx) = mpsc::unbounded_channel();
        let (kill_entered_tx, mut kill_entered_rx) = mpsc::unbounded_channel();
        let bg1_release = Arc::new(Notify::new());
        let bg1_rel = bg1_release.clone();
        let mode = Arc::new(AtomicUsize::new(0));
        let mode_r = mode.clone();
        let runner = Arc::new(FnRunner(move |job: Job| {
            let m = mode_r.fetch_add(1, Ordering::SeqCst);
            let bg_entered_tx = bg_entered_tx.clone();
            let kill_entered_tx = kill_entered_tx.clone();
            let bg1_rel = bg1_rel.clone();
            Box::pin(async move {
                match m {
                    // 0: bg1 blocks while fg runs concurrently, then completes.
                    0 => {
                        bg_entered_tx.send(job.id.clone()).unwrap();
                        bg1_rel.notified().await;
                        let mut sess = make_child_session(&job.id, &job.policy.cwd(), "bg1 done");
                        sess.usage.prompt_tokens = 10;
                        sess.usage.completion_tokens = 5;
                        Outcome {
                            result: Ok(RunResult {
                                summary: "bg1 done".into(),
                                session: sess,
                            }),
                            warnings: vec![],
                            safe_to_clean: true,
                        }
                    }
                    // 1: concurrent foreground child while bg1 is still running.
                    1 => Outcome {
                        result: Ok(RunResult {
                            summary: "fg done".into(),
                            session: make_child_session(&job.id, &job.policy.cwd(), "fg done"),
                        }),
                        warnings: vec![],
                        safe_to_clean: true,
                    },
                    // 2: bg2 fails with spawn_error.
                    2 => Outcome::error("boom".into()),
                    // 3: bg3 fails with timeout.
                    3 => Outcome {
                        result: Err(Failure::Timeout),
                        warnings: vec![],
                        safe_to_clean: true,
                    },
                    // 4: bg4 killed via Manager::kill.
                    _ => {
                        kill_entered_tx.send(job.id.clone()).unwrap();
                        job.cancel.cancelled().await;
                        Outcome {
                            result: Err(Failure::Canceled),
                            warnings: vec![],
                            safe_to_clean: true,
                        }
                    }
                }
            })
        }));

        let wake_hits = Arc::new(AtomicUsize::new(0));
        let wake_counter = wake_hits.clone();
        let (manager, policy, tools, parent_id, _) = setup_manager_custom(
            &cwd,
            &paths,
            Preference::Deny,
            false,
            3,
            runner,
            Some(Arc::new(CancelSource::new().0)),
            None,
            None,
            Some(Arc::new(move || {
                wake_counter.fetch_add(1, Ordering::SeqCst);
            })),
        )
        .await;
        let ctx = ExecContext::new(policy);

        // 1. Spawn bg1: returns immediately with BackgroundStarted.
        let r_bg1 = manager
            .spawn(ctx.clone(), bg_req("bg-one", "work"))
            .await
            .unwrap();
        assert_eq!(r_bg1.status, SpawnStatus::BackgroundStarted);
        assert_eq!(
            r_bg1.output,
            format_background_started(&r_bg1.subagent_id, "bg-one")
        );
        let entered_bg1 = tokio::time::timeout(Duration::from_secs(5), bg_entered_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(entered_bg1, r_bg1.subagent_id);
        assert_eq!(manager.active_count(), 1);
        assert_eq!(manager.pending_done_count(), 0);
        assert!(wake_hits.load(Ordering::SeqCst) >= 1);

        let lines_started = read_index_lines(&paths.subagents_index(&cwd));
        assert_eq!(lines_started.len(), 1);
        assert_eq!(lines_started[0]["event"], "started");
        assert_eq!(lines_started[0]["background"], true);
        assert!(lines_started[0].get("resumed_from").is_none());

        // Parent can still spawn and complete foreground work while bg1 is active.
        let r_fg = manager
            .spawn(ctx.clone(), req("fg-work", "quick", Isolation::None))
            .await
            .unwrap();
        assert_eq!(r_fg.status, SpawnStatus::Completed);
        assert!(r_fg.output.starts_with("[agent: completed] fg done"));
        assert_eq!(manager.active_count(), 1);

        // Release bg1 and wait for settlement.
        let wakes_before = wake_hits.load(Ordering::SeqCst);
        bg1_release.notify_one();
        manager.await_bg_drain().await;
        assert_eq!(manager.active_count(), 0);
        assert!(wake_hits.load(Ordering::SeqCst) > wakes_before);
        assert_eq!(
            manager
                .inner
                .context
                .store
                .last_assistant(&parent_id, &r_bg1.subagent_id)
                .unwrap()
                .as_deref(),
            Some("bg1 done")
        );

        // 2. bg2 error & 3. bg3 timeout.
        let r_bg2 = manager
            .spawn(ctx.clone(), bg_req("bg-err", "fail"))
            .await
            .unwrap();
        let r_bg3 = manager
            .spawn(ctx.clone(), bg_req("bg-to", "timeout"))
            .await
            .unwrap();
        manager.await_bg_drain().await;

        // 4. bg4 killed via Manager::kill.
        let r_bg4 = manager
            .spawn(ctx.clone(), bg_req("bg-kill", "hang"))
            .await
            .unwrap();
        let entered_bg4 = tokio::time::timeout(Duration::from_secs(5), kill_entered_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(entered_bg4, r_bg4.subagent_id);
        manager.kill(&r_bg4.subagent_id).unwrap();
        manager.await_bg_drain().await;
        assert_eq!(manager.active_count(), 0);

        let notices = manager.pending_notices();
        assert_eq!(notices.len(), 4, "{notices:?}");
        assert_eq!(notices[0].sub_sid, r_bg1.subagent_id);
        assert_eq!(notices[0].status, "completed");
        assert_eq!(
            notices[0].summary,
            format_background_done(&r_bg1.subagent_id, None, "bg1 done", 1, 15)
        );
        assert_eq!(notices[1].sub_sid, r_bg2.subagent_id);
        assert_eq!(notices[1].status, "failed");
        assert_eq!(
            notices[1].summary,
            format_background_failed(&r_bg2.subagent_id, "spawn_error", "boom")
        );
        assert_eq!(notices[2].sub_sid, r_bg3.subagent_id);
        assert_eq!(notices[2].status, "failed");
        assert_eq!(
            notices[2].summary,
            format_background_failed(&r_bg3.subagent_id, "timeout", "deadline exceeded")
        );
        assert_eq!(notices[3].sub_sid, r_bg4.subagent_id);
        assert_eq!(notices[3].status, "killed");
        assert_eq!(
            notices[3].summary,
            format_background_failed(
                &r_bg4.subagent_id,
                "killed",
                "terminated by user via /agents kill"
            )
        );

        let listed = manager.list_project(ListFilter::default()).await.unwrap();
        let find = |sid: &str| listed.subagents.iter().find(|s| s.sub_sid == sid).unwrap();
        assert_eq!(find(&r_bg1.subagent_id).status, Status::Completed);
        assert_eq!(find(&r_bg2.subagent_id).status, Status::Failed);
        assert_eq!(
            find(&r_bg2.subagent_id).reason.as_deref(),
            Some("spawn_error")
        );
        assert_eq!(find(&r_bg3.subagent_id).status, Status::Failed);
        assert_eq!(find(&r_bg3.subagent_id).reason.as_deref(), Some("timeout"));
        assert_eq!(find(&r_bg4.subagent_id).status, Status::Killed);

        assert!(tools.shutdown().await.is_empty());
    }

    #[tokio::test]
    async fn background_runner_panic_is_isolated_writes_failed_and_enqueues_notice() {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(dir.0.join("home"));

        let step = Arc::new(AtomicUsize::new(0));
        let step_r = step.clone();
        let runner = Arc::new(FnRunner(move |job: Job| {
            let n = step_r.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                match n {
                    0 => panic!("simulated background runner panic"),
                    1 => Outcome {
                        result: Ok(RunResult {
                            summary: "ok after panic".into(),
                            session: make_child_session(
                                &job.id,
                                &job.policy.cwd(),
                                "ok after panic",
                            ),
                        }),
                        warnings: vec![],
                        safe_to_clean: true,
                    },
                    _ => Outcome {
                        result: Ok(RunResult {
                            summary: "with diag".into(),
                            session: make_child_session(&job.id, &job.policy.cwd(), "with diag"),
                        }),
                        warnings: vec!["bg warning".into()],
                        safe_to_clean: true,
                    },
                }
            })
        }));

        let (manager, policy, tools, _, diagnostics) = setup_manager_custom(
            &cwd,
            &paths,
            Preference::Yolo,
            false,
            1,
            runner,
            Some(Arc::new(CancelSource::new().0)),
            None,
            None,
            None,
        )
        .await;
        let ctx = ExecContext::new(policy);

        let panicked = manager
            .spawn(ctx.clone(), bg_req("bg-panic", "boom"))
            .await
            .unwrap();
        assert_eq!(panicked.status, SpawnStatus::BackgroundStarted);
        manager.await_bg_drain().await;
        assert_eq!(manager.active_count(), 0);

        let notices = manager.pending_notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].sub_sid, panicked.subagent_id);
        assert_eq!(notices[0].status, "failed");
        assert_eq!(
            notices[0].summary,
            format_background_failed(&panicked.subagent_id, "spawn_error", "child runner aborted")
        );

        let listed = manager.list_project(ListFilter::default()).await.unwrap();
        assert_eq!(listed.subagents[0].status, Status::Failed);
        assert_eq!(listed.subagents[0].reason.as_deref(), Some("spawn_error"));

        // Semaphore slot released; subsequent bg task runs cleanly and delivers warning diagnostics.
        let healthy = manager
            .spawn(ctx.clone(), bg_req("bg-ok", "recover"))
            .await
            .unwrap();
        assert_eq!(healthy.status, SpawnStatus::BackgroundStarted);
        manager.await_bg_drain().await;

        let diag_run = manager.spawn(ctx, bg_req("bg-diag", "warn")).await.unwrap();
        assert_eq!(diag_run.status, SpawnStatus::BackgroundStarted);
        manager.await_bg_drain().await;
        assert_eq!(
            *diagnostics.lock().unwrap(),
            vec![format!("subagent {}: bg warning", diag_run.subagent_id)]
        );
        assert!(tools.shutdown().await.is_empty());
    }

    #[test]
    fn dropping_direct_background_spawn_during_blocking_handshake_completes_without_dangling_active()
     {
        tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let dir = TestDir::new();
                let cwd = dir.0.join("repo");
                std::fs::create_dir_all(&cwd).unwrap();
                let paths = Paths::from_root(dir.0.join("home"));

                let (clock_tx, mut clock_rx) = mpsc::unbounded_channel();
                let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let armed_c = armed.clone();
                let clock: ClockFn = Arc::new(move || {
                    if armed_c.swap(false, Ordering::SeqCst) {
                        let _ = clock_tx.send(());
                    }
                    1_700_000_000
                });

                let runner = Arc::new(FnRunner(|job: Job| {
                    Box::pin(async move {
                        Outcome {
                            result: Ok(RunResult {
                                summary: "detached handshake finished".into(),
                                session: make_child_session(
                                    &job.id,
                                    &job.policy.cwd(),
                                    "detached handshake finished",
                                ),
                            }),
                            warnings: vec![],
                            safe_to_clean: true,
                        }
                    })
                }));

                let (manager, policy, tools, _, _) = setup_manager_custom(
                    &cwd,
                    &paths,
                    Preference::Yolo,
                    false,
                    1,
                    runner,
                    Some(Arc::new(CancelSource::new().0)),
                    Some(clock),
                    None,
                    None,
                )
                .await;
                let ctx = ExecContext::new(policy);

                // Occupy the single blocking thread before spawning background handshake.
                let (release_pool, wait_pool) = std::sync::mpsc::channel();
                let blocker = tokio::task::spawn_blocking(move || wait_pool.recv());
                armed.store(true, Ordering::SeqCst);

                let spawn_task = tokio::spawn({
                    let manager = manager.clone();
                    let ctx = ctx.clone();
                    async move {
                        manager
                            .spawn(ctx, bg_req("dropped-handshake", "work"))
                            .await
                    }
                });

                tokio::time::timeout(Duration::from_secs(5), clock_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                tokio::task::yield_now().await;

                // Drop caller handle while spawn_blocking is still queued.
                spawn_task.abort();
                assert!(spawn_task.await.unwrap_err().is_cancelled());

                // Release blocking pool; detached handshake still finishes cleanly and releases slot.
                release_pool.send(()).unwrap();
                blocker.await.unwrap().unwrap();
                manager.await_bg_drain().await;

                assert_eq!(manager.active_count(), 0);
                assert_eq!(manager.pending_done_count(), 1);
                let list = manager.list_project(ListFilter::default()).await.unwrap();
                assert_eq!(list.subagents.len(), 1);
                assert_eq!(list.subagents[0].status, Status::Completed);

                // Capacity slot (limit=1) was returned cleanly.
                let next = manager
                    .spawn(ctx, bg_req("after-drop", "work"))
                    .await
                    .unwrap();
                assert_eq!(next.status, SpawnStatus::BackgroundStarted);
                manager.await_bg_drain().await;
                assert!(tools.shutdown().await.is_empty());
            });
    }

    #[tokio::test]
    async fn background_ignores_parent_turn_cancel_kill_wins_over_canceled_and_shared_semaphore() {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        let home = dir.0.join("home");
        std::fs::create_dir_all(&cwd).unwrap();
        init_git_repo(&cwd, &home);
        let paths = Paths::from_root(&home);

        let (entered_tx, mut entered_rx) = mpsc::unbounded_channel();
        let bg_release = Arc::new(Notify::new());
        let bg_rel = bg_release.clone();
        let fg_release = Arc::new(Notify::new());
        let fg_rel = fg_release.clone();
        let mode = Arc::new(AtomicUsize::new(0));
        let mode_r = mode.clone();
        let runner = Arc::new(FnRunner(move |job: Job| {
            let n = mode_r.fetch_add(1, Ordering::SeqCst);
            let entered_tx = entered_tx.clone();
            let bg_rel = bg_rel.clone();
            let fg_rel = fg_rel.clone();
            Box::pin(async move {
                match n {
                    // 0: seed completed record (bg with pre-cancelled ctx)
                    0 => Outcome {
                        result: Ok(RunResult {
                            summary: "seed done".into(),
                            session: make_child_session(&job.id, &job.policy.cwd(), "seed done"),
                        }),
                        warnings: vec![],
                        safe_to_clean: true,
                    },
                    // 1: bg task ignores parent turn cancel and finishes when released
                    1 => {
                        entered_tx.send(job.id.clone()).unwrap();
                        bg_rel.notified().await;
                        assert!(!job.cancel.is_cancelled());
                        Outcome {
                            result: Ok(RunResult {
                                summary: "survived parent cancel".into(),
                                session: make_child_session(
                                    &job.id,
                                    &job.policy.cwd(),
                                    "survived parent cancel",
                                ),
                            }),
                            warnings: vec![],
                            safe_to_clean: true,
                        }
                    }
                    // 2: fg continuation holds second semaphore slot while bg holds first
                    2 => {
                        entered_tx.send(job.id.clone()).unwrap();
                        fg_rel.notified().await;
                        Outcome {
                            result: Ok(RunResult {
                                summary: "fg cont done".into(),
                                session: make_child_session(
                                    &job.id,
                                    &job.policy.cwd(),
                                    "fg cont done",
                                ),
                            }),
                            warnings: vec![],
                            safe_to_clean: true,
                        }
                    }
                    // 3: killed bg task returning Failure::Canceled must still classify as Killed
                    3 => {
                        entered_tx.send(job.id.clone()).unwrap();
                        job.cancel.cancelled().await;
                        Outcome {
                            result: Err(Failure::Canceled),
                            warnings: vec![],
                            safe_to_clean: true,
                        }
                    }
                    _ => Outcome {
                        result: Ok(RunResult {
                            summary: "extra ok".into(),
                            session: make_child_session(&job.id, &job.policy.cwd(), "extra ok"),
                        }),
                        warnings: vec![],
                        safe_to_clean: true,
                    },
                }
            })
        }));

        let (manager, policy, tools, _, _) = setup_manager_custom(
            &cwd,
            &paths,
            Preference::Yolo,
            true,
            2,
            runner,
            Some(Arc::new(CancelSource::new().0)),
            None,
            None,
            None,
        )
        .await;

        // 1. Pre-cancelled parent ExecContext still launches background subagent.
        let (pre_src, pre_sig) = CancelSource::new();
        pre_src.cancel();
        let seed_res = manager
            .spawn(
                ExecContext::with_cancel(policy.clone(), pre_sig),
                bg_req("seed", "p"),
            )
            .await
            .unwrap();
        assert_eq!(seed_res.status, SpawnStatus::BackgroundStarted);
        manager.await_bg_drain().await;

        // 2. Live parent ExecContext spawns bg1, then cancels parent ctx: bg1 stays alive.
        let (turn_src, turn_sig) = CancelSource::new();
        let turn_ctx = ExecContext::with_cancel(policy.clone(), turn_sig);
        let bg1 = manager
            .spawn(turn_ctx, bg_req("bg-hold", "hold"))
            .await
            .unwrap();
        assert_eq!(bg1.status, SpawnStatus::BackgroundStarted);
        let _ = entered_rx.recv().await.unwrap();
        turn_src.cancel();
        assert_eq!(manager.active_count(), 1);

        // 3. Occupy 2nd slot with foreground continuation of seed_res.
        let fg_cont_handle = tokio::spawn({
            let manager = manager.clone();
            let ctx = ExecContext::new(policy.clone());
            let sid = seed_res.subagent_id.clone();
            async move {
                manager
                    .spawn(ctx, continue_req(&sid, "fg-cont", "hold", false))
                    .await
                    .unwrap()
            }
        });
        let _ = entered_rx.recv().await.unwrap();
        assert_eq!(manager.active_count(), 2);

        // 4. All 4 modes hit the shared Semaphore limit with zero index/worktree side effects.
        let index_before = read_index_lines(&paths.subagents_index(&cwd)).len();
        let ctx = ExecContext::new(policy.clone());
        let overflow_cases = vec![
            req("ov-fg-new", "p", Isolation::Worktree),
            bg_req("ov-bg-new", "p"),
            SpawnRequest {
                isolation: Isolation::Worktree,
                ..continue_req(&seed_res.subagent_id, "ov-fg-cont", "p", false)
            },
            continue_req(&seed_res.subagent_id, "ov-bg-cont", "p", true),
        ];
        for r in overflow_cases {
            let res = manager.spawn(ctx.clone(), r).await.unwrap();
            assert!(
                res.output
                    .starts_with("[agent: failed reason=too_many_subagents]"),
                "{}",
                res.output
            );
        }
        assert!(
            manager
                .inner
                .context
                .worktrees
                .as_ref()
                .unwrap()
                .list()
                .is_empty()
        );
        assert_eq!(
            read_index_lines(&paths.subagents_index(&cwd)).len(),
            index_before
        );

        // Release bg1 and fg_cont.
        bg_release.notify_one();
        fg_release.notify_one();
        let fg_cont_res = fg_cont_handle.await.unwrap();
        assert_eq!(fg_cont_res.status, SpawnStatus::Completed);
        manager.await_bg_drain().await;

        // 5. Manager::kill wins over Failure::Canceled.
        let bg2 = manager
            .spawn(ctx, bg_req("bg-kill-win", "wait"))
            .await
            .unwrap();
        let bg2_id = entered_rx.recv().await.unwrap();
        assert_eq!(bg2_id, bg2.subagent_id);
        manager.kill(&bg2_id).unwrap();
        manager.await_bg_drain().await;

        let list = manager.list_project(ListFilter::default()).await.unwrap();
        let bg1_row = list
            .subagents
            .iter()
            .find(|s| s.sub_sid == bg1.subagent_id)
            .unwrap();
        assert_eq!(bg1_row.status, Status::Completed);
        let bg2_row = list.subagents.iter().find(|s| s.sub_sid == bg2_id).unwrap();
        assert_eq!(bg2_row.status, Status::Killed);
        assert!(tools.shutdown().await.is_empty());
    }

    #[tokio::test]
    async fn missing_session_cancel_rejects_background_spawn_and_continuation_with_spawn_error() {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(dir.0.join("home"));

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_r = calls.clone();
        let runner = Arc::new(FnRunner(move |job: Job| {
            calls_r.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                Outcome {
                    result: Ok(RunResult {
                        summary: "fg ok".into(),
                        session: make_child_session(&job.id, &job.policy.cwd(), "fg ok"),
                    }),
                    warnings: vec![],
                    safe_to_clean: true,
                }
            })
        }));

        let (manager, policy, tools, _, _) = setup_manager_custom(
            &cwd,
            &paths,
            Preference::Deny,
            false,
            2,
            runner,
            None,
            None,
            None,
            None,
        )
        .await;
        let ctx = ExecContext::new(policy);

        // Foreground spawn works without session_cancel.
        let fg = manager
            .spawn(ctx.clone(), req("fg", "run", Isolation::None))
            .await
            .unwrap();
        assert_eq!(fg.status, SpawnStatus::Completed);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Background new and background continuation both return spawn_error without calling runner.
        let bg_new = manager
            .spawn(ctx.clone(), bg_req("bg-new", "run"))
            .await
            .unwrap();
        assert_eq!(bg_new.status, SpawnStatus::Failed);
        assert!(
            bg_new
                .output
                .starts_with("[agent: failed reason=spawn_error]")
        );

        let bg_cont = manager
            .spawn(
                ctx.clone(),
                continue_req(&fg.subagent_id, "bg-cont", "follow up", true),
            )
            .await
            .unwrap();
        assert_eq!(bg_cont.status, SpawnStatus::Failed);
        assert!(
            bg_cont
                .output
                .starts_with("[agent: failed reason=spawn_error]")
        );
        // Nonexistent session_id with background=true still fails with spawn_error
        // before looking up the index (never unknown_session).
        let bg_cont_missing = manager
            .spawn(
                ctx.clone(),
                continue_req(
                    "20261224-000000-deadbeefcafebabe",
                    "bg-missing",
                    "follow up",
                    true,
                ),
            )
            .await
            .unwrap();
        assert_eq!(bg_cont_missing.status, SpawnStatus::Failed);
        assert!(
            bg_cont_missing
                .output
                .starts_with("[agent: failed reason=spawn_error]"),
            "{}",
            bg_cont_missing.output
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(read_index_lines(&paths.subagents_index(&cwd)).len(), 2);

        // reset_for_new_session must preserve session_cancel == None.
        manager.reset_for_new_session().await;
        let bg_after_reset = manager.spawn(ctx, bg_req("bg-after", "run")).await.unwrap();
        assert_eq!(bg_after_reset.status, SpawnStatus::Failed);
        assert!(
            bg_after_reset
                .output
                .starts_with("[agent: failed reason=spawn_error]")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(tools.shutdown().await.is_empty());
    }

    #[test]
    fn concurrent_bg_handshake_racing_shutdown_and_reset_leaves_zero_active_and_no_tracker_adoption()
     {
        // 1. Race with reset_for_new_session() during spawn_blocking handshake.
        tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let dir = TestDir::new();
                let cwd = dir.0.join("repo");
                std::fs::create_dir_all(&cwd).unwrap();
                let paths = Paths::from_root(dir.0.join("home"));

                let (clock_tx, mut clock_rx) = mpsc::unbounded_channel();
                let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let armed_c = armed.clone();
                let clock: ClockFn = Arc::new(move || {
                    if armed_c.swap(false, Ordering::SeqCst) {
                        let _ = clock_tx.send(());
                    }
                    1_700_000_000
                });

                let runner_calls = Arc::new(AtomicUsize::new(0));
                let calls_r = runner_calls.clone();
                let runner = Arc::new(FnRunner(move |job: Job| {
                    let n = calls_r.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        Outcome {
                            result: Ok(RunResult {
                                summary: format!("run-{n}"),
                                session: make_child_session(
                                    &job.id,
                                    &job.policy.cwd(),
                                    &format!("run-{n}"),
                                ),
                            }),
                            warnings: vec![],
                            safe_to_clean: true,
                        }
                    })
                }));

                let (manager, policy, tools, _, _) = setup_manager_custom(
                    &cwd,
                    &paths,
                    Preference::Yolo,
                    false,
                    1,
                    runner,
                    Some(Arc::new(CancelSource::new().0)),
                    Some(clock),
                    None,
                    None,
                )
                .await;
                let ctx = ExecContext::new(policy);

                let (release_pool, wait_pool) = std::sync::mpsc::channel();
                let blocker = tokio::task::spawn_blocking(move || wait_pool.recv());
                armed.store(true, Ordering::SeqCst);

                let spawn_fut = tokio::spawn({
                    let manager = manager.clone();
                    let ctx = ctx.clone();
                    async move { manager.spawn(ctx, bg_req("race-reset", "p")).await.unwrap() }
                });
                clock_rx.recv().await.unwrap();
                tokio::task::yield_now().await;

                let mut reset_fut = Box::pin(manager.reset_for_new_session());
                assert!(
                    tokio::time::timeout(Duration::from_millis(20), &mut reset_fut)
                        .await
                        .is_err(),
                    "reset_for_new_session must wait for in_flight_bg drain"
                );

                release_pool.send(()).unwrap();
                blocker.await.unwrap().unwrap();
                let (spawn_res, reset) = tokio::join!(spawn_fut, reset_fut);
                drop(reset);
                let spawn_res = spawn_res.unwrap();
                assert_eq!(spawn_res.status, SpawnStatus::Failed);
                assert!(
                    spawn_res
                        .output
                        .starts_with("[agent: failed reason=canceled]")
                );
                assert_eq!(runner_calls.load(Ordering::SeqCst), 0);
                assert_eq!(manager.active_count(), 0);
                assert_eq!(manager.pending_done_count(), 0);
                assert_eq!(manager.inner.context.tracker.cumulative().total_tokens, 0);

                let list = manager.list_project(ListFilter::default()).await.unwrap();
                assert_eq!(list.subagents.len(), 1);
                assert_eq!(list.subagents[0].status, Status::Failed);
                assert_eq!(list.subagents[0].reason.as_deref(), Some("canceled"));

                // New session after reset can spawn background child normally.
                let after = manager.spawn(ctx, bg_req("post-reset", "p")).await.unwrap();
                assert_eq!(after.status, SpawnStatus::BackgroundStarted);
                manager.await_bg_drain().await;
                assert_eq!(runner_calls.load(Ordering::SeqCst), 1);
                assert_eq!(manager.pending_done_count(), 1);
                assert!(tools.shutdown().await.is_empty());
            });

        // 2. Race with shutdown() during spawn_blocking handshake.
        tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let dir = TestDir::new();
                let cwd = dir.0.join("repo");
                std::fs::create_dir_all(&cwd).unwrap();
                let paths = Paths::from_root(dir.0.join("home"));

                let (clock_tx, mut clock_rx) = mpsc::unbounded_channel();
                let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let armed_c = armed.clone();
                let clock: ClockFn = Arc::new(move || {
                    if armed_c.swap(false, Ordering::SeqCst) {
                        let _ = clock_tx.send(());
                    }
                    1_700_000_000
                });

                let runner_calls = Arc::new(AtomicUsize::new(0));
                let calls_r = runner_calls.clone();
                let runner = Arc::new(FnRunner(move |_job: Job| {
                    calls_r.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move { Outcome::error("unreachable".into()) })
                }));

                let (manager, policy, tools, _, _) = setup_manager_custom(
                    &cwd,
                    &paths,
                    Preference::Yolo,
                    false,
                    1,
                    runner,
                    Some(Arc::new(CancelSource::new().0)),
                    Some(clock),
                    None,
                    None,
                )
                .await;
                let ctx = ExecContext::new(policy);

                let (release_pool, wait_pool) = std::sync::mpsc::channel();
                let blocker = tokio::task::spawn_blocking(move || wait_pool.recv());
                armed.store(true, Ordering::SeqCst);

                let spawn_fut = tokio::spawn({
                    let manager = manager.clone();
                    let ctx = ctx.clone();
                    async move {
                        manager
                            .spawn(ctx, bg_req("race-shutdown", "p"))
                            .await
                            .unwrap()
                    }
                });
                clock_rx.recv().await.unwrap();
                tokio::task::yield_now().await;

                let mut shut_fut = Box::pin(manager.shutdown());
                assert!(
                    tokio::time::timeout(Duration::from_millis(20), &mut shut_fut)
                        .await
                        .is_err(),
                    "shutdown must wait for in_flight_bg drain"
                );

                release_pool.send(()).unwrap();
                blocker.await.unwrap().unwrap();
                let (spawn_res, ()) = tokio::join!(spawn_fut, shut_fut);
                let spawn_res = spawn_res.unwrap();
                assert_eq!(spawn_res.status, SpawnStatus::Failed);
                assert!(
                    spawn_res
                        .output
                        .starts_with("[agent: failed reason=canceled]")
                );
                assert_eq!(runner_calls.load(Ordering::SeqCst), 0);
                assert_eq!(manager.active_count(), 0);
                assert_eq!(manager.pending_done_count(), 0);

                let list = manager.list_project(ListFilter::default()).await.unwrap();
                assert_eq!(list.subagents.len(), 1);
                assert_eq!(list.subagents[0].status, Status::Failed);
                assert_eq!(list.subagents[0].reason.as_deref(), Some("canceled"));

                let rejected = manager
                    .spawn(ctx, bg_req("after-shutdown", "p"))
                    .await
                    .unwrap();
                assert_eq!(rejected.status, SpawnStatus::Failed);
                assert!(
                    rejected
                        .output
                        .starts_with("[agent: failed reason=spawn_error]")
                );
                assert!(tools.shutdown().await.is_empty());
            });
    }

    #[tokio::test]
    async fn shutdown_cancels_running_background_writes_canceled_and_delivers_diagnostic_once() {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(dir.0.join("home"));

        let (entered_tx, mut entered_rx) = mpsc::unbounded_channel();
        let runner = Arc::new(FnRunner(move |job: Job| {
            let entered_tx = entered_tx.clone();
            Box::pin(async move {
                entered_tx.send(job.id.clone()).unwrap();
                job.cancel.cancelled().await;
                Outcome {
                    result: Err(Failure::Canceled),
                    warnings: vec!["teardown warning".into()],
                    safe_to_clean: true,
                }
            })
        }));

        let (manager, policy, tools, _, diagnostics) = setup_manager_custom(
            &cwd,
            &paths,
            Preference::Yolo,
            false,
            2,
            runner,
            Some(Arc::new(CancelSource::new().0)),
            None,
            None,
            None,
        )
        .await;
        let ctx = ExecContext::new(policy);

        let bg = manager
            .spawn(ctx, bg_req("running-on-shutdown", "wait"))
            .await
            .unwrap();
        let id = entered_rx.recv().await.unwrap();
        assert_eq!(id, bg.subagent_id);

        manager.shutdown().await;
        assert_eq!(manager.active_count(), 0);
        assert_eq!(manager.pending_done_count(), 0);

        let list = manager.list_project(ListFilter::default()).await.unwrap();
        assert_eq!(list.subagents.len(), 1);
        assert_eq!(list.subagents[0].status, Status::Failed);
        assert_eq!(list.subagents[0].reason.as_deref(), Some("canceled"));
        assert_eq!(
            *diagnostics.lock().unwrap(),
            vec![format!("subagent {id}: teardown warning")]
        );
        assert!(tools.shutdown().await.is_empty());
    }

    #[tokio::test]
    async fn background_routing_passes_route_and_rejects_invalid_route_with_zero_index_side_effects()
     {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        let home = dir.0.join("home");
        let agents_dir = cwd.join(".arbitrate").join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        init_git_repo(&cwd, &home);
        std::fs::write(
            agents_dir.join("routed-bg.md"),
            "---\ndescription: Routed background\nprovider: glm\nmodel: glm-5.3\n---\nRole\n",
        )
        .unwrap();
        let paths = Paths::from_root(&home);
        let (set, stats) = arbitrate_core::agenttypes::load_for_project(&cwd, None, None);
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);

        let captured_routes = Arc::new(Mutex::new(Vec::new()));
        let routes_r = captured_routes.clone();
        let runner = Arc::new(FnRunner(move |job: Job| {
            routes_r.lock().unwrap().push(
                job.template
                    .route
                    .map(|r| (r.provider.as_str().to_owned(), r.model.to_owned())),
            );
            Box::pin(async move {
                Outcome {
                    result: Ok(RunResult {
                        summary: "routed ok".into(),
                        session: make_child_session(&job.id, &job.policy.cwd(), "routed ok"),
                    }),
                    warnings: vec![],
                    safe_to_clean: true,
                }
            })
        }));

        let (manager, policy, tools, _, _) = setup_manager_custom(
            &cwd,
            &paths,
            Preference::Yolo,
            true,
            2,
            runner,
            Some(Arc::new(CancelSource::new().0)),
            None,
            Some(Templates::new(Arc::new(set))),
            None,
        )
        .await;
        let ctx = ExecContext::new(policy.clone());

        // Invalid routes / disallowed bg combinations must fail with zero index writes.
        let bad_provider = SpawnRequest {
            provider: "unknown-provider".into(),
            ..bg_req("bad-prov", "p")
        };
        assert!(
            manager
                .spawn(ctx.clone(), bad_provider)
                .await
                .unwrap()
                .output
                .starts_with("[agent: failed reason=spawn_error]")
        );

        let bad_type = SpawnRequest {
            agent_type: "nonexistent".into(),
            ..bg_req("bad-type", "p")
        };
        assert!(
            manager
                .spawn(ctx.clone(), bad_type)
                .await
                .unwrap()
                .output
                .starts_with("[agent: failed reason=spawn_error]")
        );

        let bg_wt = SpawnRequest {
            isolation: Isolation::Worktree,
            ..bg_req("bg-wt", "p")
        };
        assert!(
            manager
                .spawn(ctx.clone(), bg_wt)
                .await
                .unwrap()
                .output
                .starts_with("[agent: failed reason=spawn_error]")
        );

        policy.set_workflow(Workflow::PlanAnalyze);
        assert!(
            manager
                .spawn(ctx.clone(), bg_req("plan-gp", "p"))
                .await
                .unwrap_err()
                .is_denied()
        );
        policy.set_workflow(Workflow::None);

        assert!(!paths.subagents_index(&cwd).exists());
        assert!(
            manager
                .inner
                .context
                .worktrees
                .as_ref()
                .unwrap()
                .list()
                .is_empty()
        );

        // Valid background route executes with resolved route.
        let ok = manager
            .spawn(
                ctx,
                SpawnRequest {
                    agent_type: "routed-bg".into(),
                    ..bg_req("valid-route", "p")
                },
            )
            .await
            .unwrap();
        assert_eq!(
            ok.status,
            SpawnStatus::BackgroundStarted,
            "unexpected failure: {}",
            ok.output
        );
        manager.await_bg_drain().await;
        assert_eq!(
            *captured_routes.lock().unwrap(),
            vec![Some(("glm".into(), "glm-5.3".into()))]
        );
        assert!(tools.shutdown().await.is_empty());
    }

    #[tokio::test]
    async fn continuation_short_sid_status_gates_and_plan_analyze() {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(dir.0.join("home"));

        let active_entered = Arc::new(Notify::new());
        let active_ent = active_entered.clone();
        let active_release = Arc::new(Notify::new());
        let active_rel = active_release.clone();
        let seen_histories = Arc::new(Mutex::new(Vec::new()));
        let hist_r = seen_histories.clone();
        let step = Arc::new(AtomicUsize::new(0));
        let step_r = step.clone();

        let runner = Arc::new(FnRunner(move |job: Job| {
            let n = step_r.fetch_add(1, Ordering::SeqCst);
            let active_ent = active_ent.clone();
            let active_rel = active_rel.clone();
            let hist_r = hist_r.clone();
            Box::pin(async move {
                hist_r.lock().unwrap().push((
                    job.id.clone(),
                    job.template.name.clone(),
                    job.initial_history.len(),
                ));
                if n == 2 {
                    active_ent.notify_one();
                    active_rel.notified().await;
                }
                Outcome {
                    result: Ok(RunResult {
                        summary: format!("reply-{n}"),
                        session: make_child_session(
                            &job.id,
                            &job.policy.cwd(),
                            &format!("reply-{n}"),
                        ),
                    }),
                    warnings: vec![],
                    safe_to_clean: true,
                }
            })
        }));

        let (manager, policy, tools, parent_id, _) = setup_manager_custom(
            &cwd,
            &paths,
            Preference::Yolo,
            false,
            3,
            runner,
            Some(Arc::new(CancelSource::new().0)),
            None,
            None,
            None,
        )
        .await;
        let ctx = ExecContext::new(policy.clone());

        // Seed Completed general-purpose and explore subagents.
        let gp = manager
            .spawn(ctx.clone(), req("gp", "first", Isolation::None))
            .await
            .unwrap();
        assert_eq!(gp.status, SpawnStatus::Completed);

        let exp = manager
            .spawn(
                ctx.clone(),
                SpawnRequest {
                    agent_type: "explore".into(),
                    ..req("exp", "inspect", Isolation::None)
                },
            )
            .await
            .unwrap();
        assert_eq!(exp.status, SpawnStatus::Completed);

        // Seed synthetic index rows for Ambiguous suffix, Promoted, Failed, Orphaned, Missing/Corrupt transcript.
        let store = manager.inner.context.store.clone();
        let seed_row = |sub_sid: &str, status: Status| {
            store
                .append_event(&Event::started(
                    sub_sid.into(),
                    1_700_000_010,
                    parent_id.clone(),
                    1,
                    "explore".into(),
                    "seeded".into(),
                    None,
                ))
                .unwrap();
            match status {
                Status::Promoted => {
                    store
                        .append_event(&Event::completed(
                            sub_sid.into(),
                            1_700_000_011,
                            Tokens::default(),
                        ))
                        .unwrap();
                    store
                        .append_event(&Event::promoted(sub_sid.into(), 1_700_000_012))
                        .unwrap();
                }
                Status::Failed => {
                    store
                        .append_event(&Event::failed(
                            sub_sid.into(),
                            1_700_000_011,
                            "spawn_error".into(),
                        ))
                        .unwrap();
                }
                Status::Orphaned => {
                    store
                        .append_event(&Event::orphaned(sub_sid.into(), 1_700_000_011))
                        .unwrap();
                }
                Status::Completed => {
                    store
                        .append_event(&Event::completed(
                            sub_sid.into(),
                            1_700_000_011,
                            Tokens::default(),
                        ))
                        .unwrap();
                }
                _ => {}
            }
        };
        let base_a = store.allocate(&parent_id, 1_700_000_010).unwrap();
        let base_b = store.allocate(&parent_id, 1_700_000_011).unwrap();
        let shared_suffix = base_a.rsplit('-').next().unwrap().to_owned();
        let head_b = base_b.rsplit_once('-').unwrap().0;
        let amb_a = base_a;
        let amb_b = format!("{head_b}-{shared_suffix}");
        let prom_id = store.allocate(&parent_id, 1_700_000_012).unwrap();
        let fail_id = store.allocate(&parent_id, 1_700_000_013).unwrap();
        let orph_id = store.allocate(&parent_id, 1_700_000_014).unwrap();
        let miss_id = store.allocate(&parent_id, 1_700_000_015).unwrap();
        let bad_id = store.allocate(&parent_id, 1_700_000_016).unwrap();
        seed_row(&amb_a, Status::Completed);
        seed_row(&amb_b, Status::Completed);
        seed_row(&prom_id, Status::Promoted);
        seed_row(&fail_id, Status::Failed);
        seed_row(&orph_id, Status::Orphaned);
        seed_row(&miss_id, Status::Completed);
        seed_row(&bad_id, Status::Completed);
        let bad_dir = paths
            .subagent_session_dir(&cwd, &parent_id, &bad_id)
            .unwrap();
        std::fs::create_dir_all(&bad_dir).unwrap();
        std::fs::write(bad_dir.join("transcript.jsonl"), "{not-valid-json\n").unwrap();

        // Spawn an active bg child to test Status::Active rejection.
        let active_bg = manager
            .spawn(ctx.clone(), bg_req("active-child", "hold"))
            .await
            .unwrap();
        active_entered.notified().await;

        let count_before = read_index_lines(&paths.subagents_index(&cwd)).len();

        // Active -> session_active
        let r_active = manager
            .spawn(
                ctx.clone(),
                continue_req(&active_bg.subagent_id, "cont", "p", false),
            )
            .await
            .unwrap();
        assert!(
            r_active
                .output
                .starts_with("[agent: failed reason=session_active]")
        );

        // Missing -> unknown_session
        let r_none = manager
            .spawn(ctx.clone(), continue_req("no-such-sid", "cont", "p", false))
            .await
            .unwrap();
        assert!(
            r_none
                .output
                .starts_with("[agent: failed reason=unknown_session]")
        );

        // Ambiguous suffix -> unknown_session listing both full IDs
        let r_amb = manager
            .spawn(
                ctx.clone(),
                continue_req(&shared_suffix, "cont", "p", false),
            )
            .await
            .unwrap();
        assert!(
            r_amb
                .output
                .starts_with("[agent: failed reason=unknown_session]")
        );
        assert!(
            r_amb.output.contains(&amb_a) && r_amb.output.contains(&amb_b),
            "{}",
            r_amb.output
        );

        // Promoted, Failed, Orphaned, missing transcript, corrupt transcript -> unknown_session
        for sid in [&prom_id, &fail_id, &orph_id, &miss_id, &bad_id] {
            let r = manager
                .spawn(ctx.clone(), continue_req(sid, "cont", "p", false))
                .await
                .unwrap();
            assert!(
                r.output
                    .starts_with("[agent: failed reason=unknown_session]"),
                "{sid}: {}",
                r.output
            );
        }
        assert_eq!(
            read_index_lines(&paths.subagents_index(&cwd)).len(),
            count_before,
            "all invalid continuation gates must produce zero index writes"
        );

        // A crash between transcript publication and the terminal append can leave
        // a readable transcript on a row subsequently reconciled as orphaned.
        let mut stranded = make_child_session(&orph_id, &cwd, "never committed");
        store
            .save_transcript(&parent_id, &mut stranded, 1_700_000_012)
            .unwrap();
        for background in [false, true] {
            let result = manager
                .spawn(ctx.clone(), continue_req(&orph_id, "cont", "p", background))
                .await
                .unwrap();
            assert!(
                result
                    .output
                    .starts_with("[agent: failed reason=unknown_session]"),
                "{}",
                result.output
            );
            assert!(result.output.contains("status=orphaned"));
            assert!(result.output.contains("transcript.jsonl"));
        }
        assert_eq!(
            read_index_lines(&paths.subagents_index(&cwd)).len(),
            count_before
        );
        active_release.notify_one();
        manager.await_bg_drain().await;

        // PlanAnalyze ignores caller subagent_type and enforces rec.agent_type.
        policy.set_workflow(Workflow::PlanAnalyze);
        let denied = manager
            .spawn(
                ctx.clone(),
                SpawnRequest {
                    agent_type: "explore".into(),
                    ..continue_req(&gp.subagent_id, "try-gp", "p", false)
                },
            )
            .await
            .unwrap_err();
        assert!(denied.is_denied());

        // Unique short suffix of `exp` succeeds even when caller passes `general-purpose`.
        let short_exp = exp.subagent_id.rsplit('-').next().unwrap();
        let allowed_bg = manager
            .spawn(
                ctx,
                SpawnRequest {
                    agent_type: "general-purpose".into(),
                    ..continue_req(short_exp, "cont-exp", "p", true)
                },
            )
            .await
            .unwrap();
        assert_eq!(allowed_bg.status, SpawnStatus::BackgroundStarted);
        manager.await_bg_drain().await;

        let lines = read_index_lines(&paths.subagents_index(&cwd));
        let started_bg_cont = lines
            .iter()
            .find(|l| l["event"] == "started" && l["sub_sid"] == allowed_bg.subagent_id)
            .unwrap();
        assert_eq!(started_bg_cont["background"], true);
        assert_eq!(started_bg_cont["resumed_from"], exp.subagent_id);
        let latest = manager.latest_pending_notice().unwrap();
        assert_eq!(latest.sub_sid, allowed_bg.subagent_id);
        assert_eq!(
            latest.summary,
            format_background_done(
                &allowed_bg.subagent_id,
                Some(&exp.subagent_id),
                "reply-3",
                1,
                0
            )
        );
        {
            let hist = seen_histories.lock().unwrap();
            assert_eq!(hist.last().unwrap().1, "explore");
            assert_eq!(hist.last().unwrap().2, 1);
        }

        assert!(tools.shutdown().await.is_empty());
    }

    #[test]
    fn notifier_fifo_uncommitted_preservation_and_sync_fallback_without_tokio() {
        use crate::hooks::{
            HookError, HookFuture, PrePromptHook, PrePromptIn, PrePromptOut, Registry as HookReg,
        };

        struct FailHook;
        impl PrePromptHook for FailHook {
            fn on_pre_prompt<'a>(
                &'a self,
                _: PrePromptIn<'a>,
                _: Option<&'a CancelSignal>,
            ) -> HookFuture<'a, Result<PrePromptOut, HookError>> {
                Box::pin(async { Err("downstream pre_prompt failed".into()) })
            }
        }

        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(dir.0.join("home"));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let (manager, tools, prepared_for_sync) = rt.block_on(async {
            let step = Arc::new(AtomicUsize::new(0));
            let step_r = step.clone();
            let runner = Arc::new(FnRunner(move |job: Job| {
                let n = step_r.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    Outcome {
                        result: Ok(RunResult {
                            summary: format!("summary-{n}"),
                            session: make_child_session(
                                &job.id,
                                &job.policy.cwd(),
                                &format!("summary-{n}"),
                            ),
                        }),
                        warnings: vec![],
                        safe_to_clean: true,
                    }
                })
            }));
            let (manager, policy, tools, _, _) = setup_manager_custom(
                &cwd,
                &paths,
                Preference::Deny,
                false,
                2,
                runner,
                Some(Arc::new(CancelSource::new().0)),
                None,
                None,
                None,
            )
            .await;
            let ctx = ExecContext::new(policy);

            // 1. Empty notices -> prompt untouched.
            let mut empty_reg = HookReg::default();
            empty_reg.register_pre_prompt("bgNotifier", Arc::new(Notifier::new(manager.clone())));
            let prep_empty = empty_reg
                .apply_pre_prompt(
                    PrePromptIn {
                        user_text: "hello",
                        history: &[],
                    },
                    None,
                )
                .await
                .unwrap();
            let (text, prepend, commit) = prep_empty.into_parts();
            assert_eq!(text, "hello");
            assert!(prepend.is_empty());
            commit.commit();

            // Produce two notices in FIFO order.
            let b1 = manager
                .spawn(ctx.clone(), bg_req("first", "p1"))
                .await
                .unwrap();
            manager.await_bg_drain().await;
            let b2 = manager.spawn(ctx, bg_req("second", "p2")).await.unwrap();
            manager.await_bg_drain().await;
            assert_eq!(manager.pending_done_count(), 2);

            // 2. Subsequent hook fails -> notices preserved, zero notified events.
            let mut failing_reg = HookReg::default();
            failing_reg.register_pre_prompt("bgNotifier", Arc::new(Notifier::new(manager.clone())));
            failing_reg.register_pre_prompt("fail", Arc::new(FailHook));
            assert!(
                failing_reg
                    .apply_pre_prompt(
                        PrePromptIn {
                            user_text: "user-msg",
                            history: &[],
                        },
                        None
                    )
                    .await
                    .is_err()
            );
            assert_eq!(manager.pending_done_count(), 2);

            // 3. Drop prepared commit without executing on_commit -> notices preserved, FIFO verified.
            let mut ok_reg = HookReg::default();
            ok_reg.register_pre_prompt("bgNotifier", Arc::new(Notifier::new(manager.clone())));
            let prep_drop = ok_reg
                .apply_pre_prompt(
                    PrePromptIn {
                        user_text: "user-msg",
                        history: &[],
                    },
                    None,
                )
                .await
                .unwrap();
            let (text, prepend, _uncommitted) = prep_drop.into_parts();
            assert_eq!(text, "user-msg");
            assert_eq!(prepend.len(), 2);
            assert!(
                prepend[0]
                    .content
                    .starts_with("<context>\n[agent: background done")
            );
            assert!(prepend[0].content.contains(&b1.subagent_id));
            assert!(prepend[0].content.ends_with("\n</context>"));
            assert!(prepend[1].content.contains(&b2.subagent_id));
            drop(_uncommitted);
            assert_eq!(manager.pending_done_count(), 2);

            // Prepare a commit to run OUTSIDE any Tokio runtime.
            let prep_sync = ok_reg
                .apply_pre_prompt(
                    PrePromptIn {
                        user_text: "final-msg",
                        history: &[],
                    },
                    None,
                )
                .await
                .unwrap();
            (manager, tools, prep_sync)
        });

        // Drop runtime so Handle::try_current() is Err during commit().
        drop(rt);
        assert!(tokio::runtime::Handle::try_current().is_err());
        let (_, _, commit) = prepared_for_sync.into_parts();
        commit.commit();

        assert_eq!(manager.pending_done_count(), 0);
        let rt2 = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt2.block_on(async {
            manager.flush_notified().await;
            let list = manager.list_project(ListFilter::default()).await.unwrap();
            assert_eq!(list.subagents.len(), 2);
            assert!(list.subagents.iter().all(|s| s.notified));
            assert_eq!(manager.recover_notices().await.unwrap(), 0);
            assert!(tools.shutdown().await.is_empty());
        });
    }

    #[test]
    fn flush_notified_concurrent_waiters_and_cancellation_safety() {
        tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                use crate::hooks::{PrePromptIn, Registry as HookReg};

                let dir = TestDir::new();
                let cwd = dir.0.join("repo");
                std::fs::create_dir_all(&cwd).unwrap();
                let paths = Paths::from_root(dir.0.join("home"));

                let runner = Arc::new(FnRunner(|job: Job| {
                    Box::pin(async move {
                        Outcome {
                            result: Ok(RunResult {
                                summary: "done".into(),
                                session: make_child_session(&job.id, &job.policy.cwd(), "done"),
                            }),
                            warnings: vec![],
                            safe_to_clean: true,
                        }
                    })
                }));

                let (manager, policy, tools, _, _) = setup_manager_custom(
                    &cwd,
                    &paths,
                    Preference::Deny,
                    false,
                    1,
                    runner,
                    Some(Arc::new(CancelSource::new().0)),
                    None,
                    None,
                    None,
                )
                .await;
                let ctx = ExecContext::new(policy);

                let bg = manager.spawn(ctx, bg_req("flush", "p")).await.unwrap();
                manager.await_bg_drain().await;

                let mut reg = HookReg::default();
                reg.register_pre_prompt("bgNotifier", Arc::new(Notifier::new(manager.clone())));
                let prep = reg
                    .apply_pre_prompt(
                        PrePromptIn {
                            user_text: "go",
                            history: &[],
                        },
                        None,
                    )
                    .await
                    .unwrap();
                let (_, _, commit) = prep.into_parts();

                // Block the sole blocking thread before committing notified write.
                let (release_pool, wait_pool) = std::sync::mpsc::channel();
                let blocker = tokio::task::spawn_blocking(move || wait_pool.recv());
                commit.commit();

                let mut w1 = tokio::spawn({
                    let m = manager.clone();
                    async move { m.flush_notified().await }
                });
                let w2 = tokio::spawn({
                    let m = manager.clone();
                    async move { m.flush_notified().await }
                });
                let w3 = tokio::spawn({
                    let m = manager.clone();
                    async move { m.flush_notified().await }
                });
                assert!(
                    tokio::time::timeout(Duration::from_millis(20), &mut w1)
                        .await
                        .is_err(),
                    "flush_notified must wait while notified write is in flight"
                );
                w1.abort();
                assert!(w1.await.unwrap_err().is_cancelled());

                release_pool.send(()).unwrap();
                blocker.await.unwrap().unwrap();
                tokio::time::timeout(Duration::from_secs(5), w2)
                    .await
                    .unwrap()
                    .unwrap();
                tokio::time::timeout(Duration::from_secs(5), w3)
                    .await
                    .unwrap()
                    .unwrap();

                let lines = read_index_lines(&paths.subagents_index(&cwd));
                assert!(
                    lines
                        .iter()
                        .any(|l| l["event"] == "notified" && l["sub_sid"] == bg.subagent_id)
                );
                assert_eq!(manager.recover_notices().await.unwrap(), 0);
                assert!(tools.shutdown().await.is_empty());
            });
    }

    #[tokio::test]
    async fn recover_notices_12_cases_and_stable_ended_at_ordering() {
        let dir = TestDir::new();
        let cwd = dir.0.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(dir.0.join("home"));

        let runner = Arc::new(FnRunner(|_: Job| {
            Box::pin(async { Outcome::error("unused".into()) })
        }));
        let (manager, _, tools, parent_id, _) = setup_manager_custom(
            &cwd,
            &paths,
            Preference::Deny,
            false,
            1,
            runner,
            Some(Arc::new(CancelSource::new().0)),
            None,
            None,
            None,
        )
        .await;
        let store = manager.inner.context.store.clone();
        let other_parent = generate_id_at(1_700_000_999).unwrap();

        let add = |sid: &str, p: &str, bg: bool, desc: &str| {
            store
                .append_event(
                    &Event::started(
                        sid.into(),
                        1_700_000_000,
                        p.into(),
                        1,
                        "general-purpose".into(),
                        desc.into(),
                        None,
                    )
                    .with_background(bg),
                )
                .unwrap();
        };

        // 1. bg Completed with valid transcript + resumed_from (ended_at = 300)
        let s_origin = store.allocate(&parent_id, 1_700_000_000).unwrap();
        let s_ok = store.allocate(&parent_id, 1_700_000_001).unwrap();
        store
            .append_event(
                &Event::started(
                    s_ok.clone(),
                    1_700_000_000,
                    parent_id.clone(),
                    1,
                    "general-purpose".into(),
                    "bg-completed-ok".into(),
                    None,
                )
                .with_background(true)
                .with_resumed_from(Some(s_origin.clone())),
            )
            .unwrap();
        let mut sess_ok = make_child_session(&s_ok, &cwd, "recovered summary");
        store
            .save_transcript(&parent_id, &mut sess_ok, 300)
            .unwrap();
        store
            .append_event(&Event::completed(
                s_ok.clone(),
                300,
                Tokens {
                    prompt: 10,
                    completion: 5,
                    cache_hit: 0,
                },
            ))
            .unwrap();

        // 2. bg Completed with missing transcript (ended_at = 100 -> first)
        let s_miss = store.allocate(&parent_id, 1_700_000_002).unwrap();
        add(&s_miss, &parent_id, true, "bg-completed-missing");
        store
            .append_event(&Event::completed(s_miss.clone(), 100, Tokens::default()))
            .unwrap();

        // 3. bg Completed with whitespace-only transcript (ended_at = 200 -> tied #1)
        let s_empty = store.allocate(&parent_id, 1_700_000_003).unwrap();
        add(&s_empty, &parent_id, true, "bg-completed-empty");
        let mut sess_empty = make_child_session(&s_empty, &cwd, "   \n\t ");
        store
            .save_transcript(&parent_id, &mut sess_empty, 200)
            .unwrap();
        store
            .append_event(&Event::completed(s_empty.clone(), 200, Tokens::default()))
            .unwrap();

        // 4. bg Failed (ended_at = 200 -> tied #2)
        let s_fail = store.allocate(&parent_id, 1_700_000_004).unwrap();
        add(&s_fail, &parent_id, true, "bg-failed");
        store
            .append_event(&Event::failed(s_fail.clone(), 200, "timeout".into()))
            .unwrap();

        // 5. bg Orphaned (ended_at = 250)
        let s_orph = store.allocate(&parent_id, 1_700_000_005).unwrap();
        add(&s_orph, &parent_id, true, "bg-orphaned");
        store
            .append_event(&Event::orphaned(s_orph.clone(), 250))
            .unwrap();

        // 6. sync Completed -> excluded
        let s_sync_ok = store.allocate(&parent_id, 1_700_000_006).unwrap();
        add(&s_sync_ok, &parent_id, false, "sync-completed");
        store
            .append_event(&Event::completed(s_sync_ok, 50, Tokens::default()))
            .unwrap();

        // 7. sync Failed -> excluded
        let s_sync_fail = store.allocate(&parent_id, 1_700_000_007).unwrap();
        add(&s_sync_fail, &parent_id, false, "sync-failed");
        store
            .append_event(&Event::failed(s_sync_fail, 51, "spawn_error".into()))
            .unwrap();

        // 8. already notified bg Completed -> excluded
        let s_notified = store.allocate(&parent_id, 1_700_000_008).unwrap();
        add(&s_notified, &parent_id, true, "already-notified");
        store
            .append_event(&Event::completed(s_notified.clone(), 52, Tokens::default()))
            .unwrap();
        store
            .append_event(&Event::notified(s_notified, 53))
            .unwrap();

        // 9. other parent_sid -> excluded
        let s_other = store.allocate(&other_parent, 1_700_000_009).unwrap();
        add(&s_other, &other_parent, true, "other-parent");
        store
            .append_event(&Event::completed(s_other, 54, Tokens::default()))
            .unwrap();

        // 10. bg Active -> excluded
        let s_active = store.allocate(&parent_id, 1_700_000_010).unwrap();
        add(&s_active, &parent_id, true, "still-active");

        // 11. bg Killed -> excluded
        let s_killed = store.allocate(&parent_id, 1_700_000_011).unwrap();
        add(&s_killed, &parent_id, true, "killed");
        store.append_event(&Event::killed(s_killed, 55)).unwrap();

        // 12. bg Promoted -> excluded
        let s_prom = store.allocate(&parent_id, 1_700_000_012).unwrap();
        add(&s_prom, &parent_id, true, "promoted");
        store
            .append_event(&Event::completed(s_prom.clone(), 56, Tokens::default()))
            .unwrap();
        store.append_event(&Event::promoted(s_prom, 57)).unwrap();

        // Empty active_id skips recovery.
        *manager.inner.context.active_id.write().unwrap() = String::new();
        assert_eq!(manager.recover_notices().await.unwrap(), 0);

        *manager.inner.context.active_id.write().unwrap() = parent_id.clone();
        assert_eq!(manager.recover_notices().await.unwrap(), 5);
        // Second call without consuming does not duplicate pending entries.
        assert_eq!(manager.recover_notices().await.unwrap(), 0);

        let notices = manager.pending_notices();
        let ids: Vec<&str> = notices.iter().map(|n| n.sub_sid.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                s_miss.as_str(),
                s_empty.as_str(),
                s_fail.as_str(),
                s_orph.as_str(),
                s_ok.as_str()
            ]
        );

        assert_eq!(
            notices[0].summary,
            format_background_lost(&s_miss, "completed", "bg-completed-missing")
        );
        assert_eq!(
            notices[1].summary,
            format_background_lost(&s_empty, "completed", "bg-completed-empty")
        );
        assert_eq!(
            notices[2].summary,
            format_background_failed(
                &s_fail,
                "timeout",
                "terminal state found on resume; failed runs backfill status only"
            )
        );
        assert_eq!(
            notices[3].summary,
            format_background_lost(&s_orph, "orphaned", "bg-orphaned")
        );
        assert_eq!(
            notices[4].summary,
            format_background_resumed(&s_ok, Some(&s_origin), "recovered summary", 15)
        );
        assert!(notices[4].summary.contains("resumed-from:"));
        assert!(!notices[4].summary.contains("turns:"));

        assert!(tools.shutdown().await.is_empty());
    }

    #[tokio::test]
    async fn concurrent_bg_drain_and_immediate_respawn_never_deadlocks_or_leaks_permit() {
        let dir = TestDir::new();
        let cwd = dir.0.join("proj");
        let home = dir.0.join("home");
        std::fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(&home);

        let runner: Arc<dyn Runner> = Arc::new(FnRunner(move |job: Job| {
            Box::pin(async move {
                job.cancel.cancelled().await;
                Outcome {
                    result: Err(Failure::Canceled),
                    warnings: vec![],
                    safe_to_clean: true,
                }
            })
        }));

        let (manager, policy, tools, _, _) =
            setup_manager(&cwd, &paths, Preference::Yolo, false, 3, runner).await;
        let ctx = ExecContext::new(policy);

        // Stress concurrent background teardown (3 tasks cancelling simultaneously) +
        // immediate respawn at full semaphore capacity after reset_for_new_session().await.
        for round in 0..8 {
            let mut started_ids = Vec::new();
            for i in 0..3 {
                let res = manager
                    .spawn(
                        ctx.clone(),
                        bg_req(&format!("r{round}-t{i}"), "block until reset"),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    res.status,
                    SpawnStatus::BackgroundStarted,
                    "round {round} slot {i} must not hit spurious too_many_subagents: {}",
                    res.output
                );
                started_ids.push(res.subagent_id);
            }
            tokio::time::timeout(Duration::from_secs(5), manager.reset_for_new_session())
                .await
                .expect("reset_for_new_session must not deadlock on concurrent bg_tx updates");
            assert_eq!(manager.active_count(), 0);
        }

        // Also stress concurrent commit_notified writes + flush_notified().
        let fast_runner: Arc<dyn Runner> = Arc::new(FnRunner(|job: Job| {
            let cwd = job.policy.cwd().to_path_buf();
            Box::pin(async move {
                Outcome {
                    result: Ok(RunResult {
                        summary: "ok".into(),
                        session: make_child_session(&job.id, &cwd, "ok"),
                    }),
                    warnings: vec![],
                    safe_to_clean: true,
                }
            })
        }));
        let (mgr2, policy2, tools2, _, _) =
            setup_manager(&cwd, &paths, Preference::Yolo, false, 3, fast_runner).await;
        let ctx2 = ExecContext::new(policy2);
        for round in 0..5 {
            let mut sids = Vec::new();
            for i in 0..3 {
                let r = mgr2
                    .spawn(ctx2.clone(), bg_req(&format!("n{round}-{i}"), "fast"))
                    .await
                    .unwrap();
                assert_eq!(r.status, SpawnStatus::BackgroundStarted);
                sids.push(r.subagent_id);
            }
            tokio::time::timeout(Duration::from_secs(5), mgr2.await_bg_drain())
                .await
                .expect("bg drain must complete");
            let generation = mgr2.inner.lifecycle.lock().unwrap().generation;
            for sid in sids {
                mgr2.commit_notified(vec![sid], generation);
            }
            tokio::time::timeout(Duration::from_secs(5), mgr2.flush_notified())
                .await
                .expect("flush_notified must not deadlock on concurrent notified_tx updates");
        }

        manager.shutdown().await;
        mgr2.shutdown().await;
        assert!(tools.shutdown().await.is_empty());
        assert!(tools2.shutdown().await.is_empty());
    }
}
