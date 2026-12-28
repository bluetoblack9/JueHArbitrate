//! Session ownership shared by the interactive driver and the CLI host.
use arbitrate_agent::{
    Event,
    agent::{AgentControl, SummaryError},
    goal::{DeepSeekJudge, Judge, TurnResult, Verdict},
    plan_bridge::PlanBridge,
    session::{GoalHandle, SessionRuntime},
    sysprompt,
};
use arbitrate_core::types::{FilePart, ImagePart, Message, Usage};
use arbitrate_state::checkpoint::CheckpointManager;
use arbitrate_tools::{
    cancel::CancelSignal,
    permission::{Preference, Workflow},
};
use arbitrate_tui::{
    model::{Mode, Startup},
    ports::{AgentHandle, BoxFuture, GoalPanelProvider, IdleSync, Prediction, PredictionToken},
    statusbar::UsageSnapshot,
};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::{Mutex as Slot, mpsc};

pub type CheckpointFactory = Arc<dyn Fn(&str) -> Option<Arc<CheckpointManager>> + Send + Sync>;
#[derive(Default)]
struct Changes {
    model: Option<String>,
    effort: Option<String>,
    label: Option<String>,
}
impl Changes {
    fn apply(&mut self, s: &mut SessionRuntime) -> Result<(), String> {
        if let Some(value) = &self.model {
            s.agent.set_model(value)?;
            self.model = None;
        }
        if let Some(value) = &self.effort {
            s.agent.set_effort(value)?;
            self.effort = None;
        }
        if let Some(value) = &self.label {
            s.agent.set_mode_label(value)?;
            self.label = None;
        }
        Ok(())
    }

    /// Apply queued changes while idle and clear them even if an invalid change
    /// fails so subsequent unrelated prompts are not permanently wedged.
    fn apply_and_clear(&mut self, s: &mut SessionRuntime) -> Result<(), String> {
        if s.agent.is_active() {
            return Err("agent: prompt in progress".into());
        }
        let mut first_err = None;
        if let Some(value) = self.model.take()
            && let Err(err) = s.agent.set_model(&value)
        {
            first_err.get_or_insert(err);
        }
        if let Some(value) = self.effort.take()
            && let Err(err) = s.agent.set_effort(&value)
        {
            first_err.get_or_insert(err);
        }
        if let Some(value) = self.label.take()
            && let Err(err) = s.agent.set_mode_label(&value)
        {
            first_err.get_or_insert(err);
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}
pub struct SessionHost {
    state: Slot<Option<SessionRuntime>>,
    control: AgentControl,
    bridge: Arc<PlanBridge>,
    published: RwLock<Startup>,
    changes: Mutex<Changes>,
    last_sync_error: Mutex<Option<String>>,
    checkpoints: Option<CheckpointFactory>,
    goal: GoalHandle,
    judge: Option<DeepSeekJudge>,
}
fn snapshot(s: &SessionRuntime, mut start: Startup) -> Startup {
    start.session_id = s.id.clone();
    start.turn_version = s.turn_version();
    start.resume_goal = s.goal();
    start.history = s.agent.messages();
    start.skills = s.skills();
    start.counts = Some(s.counts());
    start.usage = UsageSnapshot::from(s.tracker.as_ref());
    start.status.model = s.agent.model().into();
    start.status.effort = s.agent.effort().into();
    start.status.mode = match s.policy().workflow() {
        Workflow::PlanAnalyze => Mode::Analyze,
        Workflow::PlanExecute => Mode::Execute,
        Workflow::None if s.policy().pref() == Preference::Yolo => Mode::Yolo,
        Workflow::None => Mode::Ask,
    };
    if let Some(sub) = &s.subagents {
        start.status.agents = sub.active_count();
        start.status.bg_done = sub.pending_done_count();
    }
    start.plan = Some(s.bridge.plan.snapshot());
    start
}
impl SessionHost {
    pub fn new(
        s: SessionRuntime,
        mut template: Startup,
        checkpoints: Option<CheckpointFactory>,
    ) -> Self {
        let control = s.agent.control();
        let bridge = s.bridge.clone();
        let goal = s.goal_handle();
        let judge = s.goal_judge();
        template.goal_available = judge.is_some();
        let start = snapshot(&s, template);
        Self {
            state: Slot::new(Some(s)),
            control,
            bridge,
            published: RwLock::new(start),
            changes: Mutex::default(),
            last_sync_error: Mutex::default(),
            checkpoints,
            goal,
            judge,
        }
    }
    fn access<T>(
        &self,
        f: impl FnOnce(&mut SessionRuntime) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut lock = self.state.try_lock().map_err(|_| "session busy")?;
        f(lock.as_mut().ok_or("session closed")?)
    }
    pub fn with_runtime<T>(&self, read: impl FnOnce(&SessionRuntime) -> T) -> Result<T, String> {
        self.access(|s| Ok(read(s)))
    }
    pub fn startup(&self) -> Startup {
        self.published.read().unwrap().clone()
    }
    pub fn turn_version(&self) -> u64 {
        self.control.turn_version()
    }
    pub fn sync_idle(&self) -> IdleSync {
        let start = self.startup();
        let error = self.last_sync_error.lock().unwrap().take();
        IdleSync {
            model: start.status.model,
            effort: start.status.effort,
            error,
        }
    }
    pub fn usage(&self) -> UsageSnapshot {
        self.with_runtime(|s| UsageSnapshot::from(s.tracker.as_ref()))
            .unwrap_or_else(|_| self.published.read().unwrap().usage)
    }
    fn publish(&self, s: &SessionRuntime, switched: bool) {
        let mut start = self.published.write().unwrap();
        let mut template = std::mem::take(&mut *start);
        if switched {
            template.resumed = false
        }
        *start = snapshot(s, template);
    }
    fn update(&self, f: impl FnOnce(&mut Changes)) -> Result<(), String> {
        self.access(|s| {
            let mut changes = self.changes.lock().unwrap();
            f(&mut changes);
            if !s.agent.is_active() {
                changes.apply(s)?;
                self.publish(s, false);
            }
            Ok(())
        })
    }
    pub fn cycle_mode(&self, mode: Mode) -> Result<(), String> {
        self.access(|s| {
            let policy = s.policy();
            s.bridge.reset();
            policy.set_pref(if mode == Mode::Yolo {
                Preference::Yolo
            } else {
                Preference::Ask
            });
            policy.set_workflow(match mode {
                Mode::Analyze => Workflow::PlanAnalyze,
                Mode::Execute => Workflow::PlanExecute,
                _ => Workflow::None,
            });
            let label = sysprompt::mode_label(policy.pref(), policy.workflow());
            let mut changes = self.changes.lock().unwrap();
            changes.label = Some(label.into());
            if !s.agent.is_active() {
                changes.apply(s)?;
                self.publish(s, false)
            }
            Ok(())
        })
    }
    pub fn revoke_preapproval(&self) {
        self.bridge.interrupt();
    }
    pub fn prediction(&self, cancel: CancelSignal) -> Option<Prediction> {
        self.with_runtime(|s| s.history_snapshot())
            .ok()?
            .ok()?
            .map(|snapshot| Prediction::detached(snapshot, cancel))
    }
    pub async fn switch(
        &self,
        command: &str,
        cancel: CancelSignal,
    ) -> Result<(Startup, Vec<String>), String> {
        let mut slot = self.state.lock().await;
        let s = slot.as_mut().ok_or("session closed")?;
        if cancel.is_cancelled() {
            return Err("session switch cancelled".into());
        }
        if let Err(err) = self.changes.lock().unwrap().apply_and_clear(s) {
            self.publish(s, false);
            return Err(err);
        }
        let factory = |id: &str| self.checkpoints.as_ref().and_then(|make| make(id));
        let diagnostics = match command {
            "/clear" => {
                s.reset_for_new(&cancel, None, None, factory)
                    .await?
                    .diagnostics
            }
            "/branch" => {
                s.fork_session_cancellable(&cancel, factory)
                    .await?
                    .diagnostics
            }
            "/compact" => {
                if s.agent.messages().len() <= 2 {
                    return Err("not enough conversation to compact".into());
                }
                let (source, signal) = cancel.child();
                let compact = s.compact_session(&signal, factory);
                tokio::pin!(compact);
                tokio::select!{
                    result=&mut compact=>result,
                    _=tokio::time::sleep(std::time::Duration::from_secs(60))=>{source.cancel();compact.await}
                }?.diagnostics
            }
            _ => return Err("unknown session command".into()),
        };
        match command {
            "/branch" => s.bridge.revoke_batch(),
            "/compact" => s.bridge.reset(),
            _ => {}
        }
        s.policy().set_workflow(s.policy().workflow());
        self.publish(s, true);
        Ok((self.startup(), diagnostics))
    }
    pub async fn shutdown(&self) -> Vec<String> {
        let Some(mut s) = self.state.lock().await.take() else {
            return vec![];
        };
        s.agent.cancel();
        s.agent.wait_idle().await;
        let mut warnings = vec![];
        if let Err(e) = self.changes.lock().unwrap().apply_and_clear(&mut s) {
            warnings.push(e)
        }
        if let Err(e) = s.sync_settings().await {
            warnings.push(e)
        }
        warnings.extend(s.shutdown().await);
        warnings
    }
}

impl GoalPanelProvider for SessionHost {
    fn set_active(&self, active: bool) {
        self.goal.set_active(active);
    }

    fn set_goal(&self, session_id: String, condition: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let slot = self.state.lock().await;
            if slot.is_none() {
                return Err("session closed".into());
            }
            self.goal.set(&session_id, condition).await?;
            let persisted = slot
                .as_ref()
                .expect("goal update still owns the session slot")
                .goal();
            self.published.write().unwrap().resume_goal = persisted;
            Ok(())
        })
    }

    fn judge(
        &self,
        condition: String,
        work: TurnResult,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<Verdict, String>> {
        Box::pin(async move {
            let judge = self.judge.as_ref().ok_or("judge unavailable")?;
            judge.judge(&condition, &work, &cancel).await
        })
    }
}

impl AgentHandle for SessionHost {
    fn prompt(&self, text: &str, cancel: CancelSignal) -> Result<mpsc::Receiver<Event>, String> {
        self.prompt_files(text, vec![], vec![], cancel)
    }
    fn prompt_files(
        &self,
        text: &str,
        images: Vec<ImagePart>,
        files: Vec<FilePart>,
        cancel: CancelSignal,
    ) -> Result<mpsc::Receiver<Event>, String> {
        self.access(|s| {
            let applied = self.changes.lock().unwrap().apply_and_clear(s);
            self.publish(s, false);
            applied?;
            s.agent.prompt_files(text, images, files, cancel)
        })
    }
    fn messages(&self) -> Vec<Message> {
        self.with_runtime(|s| s.agent.messages())
            .unwrap_or_else(|_| self.startup().history)
    }
    fn reset(&self, history: Vec<Message>) -> Result<(), String> {
        self.access(|s| s.agent.reset(history))
    }
    fn summarise(
        &self,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<(String, Usage), SummaryError>> {
        Box::pin(async move {
            let lock = self.state.lock().await;
            let s = lock.as_ref().ok_or_else(|| SummaryError {
                message: "session closed".into(),
                usage: Usage::default(),
            })?;
            s.agent.summarise(&cancel).await
        })
    }
    fn set_model(&self, model: &str) -> Result<(), String> {
        self.update(|c| c.model = Some(model.into()))
    }
    fn set_effort(&self, value: &str) -> Result<(), String> {
        self.update(|c| c.effort = Some(value.into()))
    }
    fn set_mode_label(&self, label: &str) -> Result<(), String> {
        self.update(|c| c.label = Some(label.into()))
    }
    fn attach_predicted_next(&self, text: &str) -> Result<(), String> {
        self.access(|s| s.agent.attach_predicted_next(text))
    }
    fn record_prediction(
        &self,
        token: PredictionToken,
        prediction: String,
        cancel: CancelSignal,
    ) -> BoxFuture<'_, Result<bool, String>> {
        Box::pin(async move {
            let mut slot = self.state.lock().await;
            let s = slot.as_mut().ok_or("session closed")?;
            s.record_prediction(&token.into(), &prediction, &cancel)
                .await
        })
    }
    fn cancel(&self) {
        self.control.cancel();
    }
    fn wait_idle(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.control.wait_idle().await;
            let mut slot = self.state.lock().await;
            if let Some(s) = slot.as_mut() {
                let error = self.changes.lock().unwrap().apply_and_clear(s).err();
                *self.last_sync_error.lock().unwrap() = error;
                self.publish(s, false);
            }
        })
    }
}
