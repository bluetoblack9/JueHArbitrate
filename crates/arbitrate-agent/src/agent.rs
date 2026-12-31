use crate::{Event, hooks, sysprompt};
use arbitrate_core::types::{FilePart, ImagePart, Message, Usage};
use arbitrate_state::checkpoint::CheckpointManager;
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource},
    tools::{CheckpointSlot, SessionTools, think},
};
use std::{
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tokio::sync::{mpsc, watch};
mod dispatch;
mod summary;
mod turn;
#[derive(Debug)]
pub struct SummaryError {
    pub message: String,
    pub usage: Usage,
}

#[derive(Clone)]
pub enum Lane {
    DeepSeek(Arc<arbitrate_deepseek::Client>),
    Provider(Arc<dyn arbitrate_llm::Provider>),
}

#[derive(Clone)]
pub struct ToolSession {
    pub tools: Arc<SessionTools>,
    pub bridge: Arc<crate::plan_bridge::PlanBridge>,
}
pub type ImageSource = dyn Fn(&str) -> Result<String, String> + Send + Sync;
pub type IdSource = dyn Fn() -> String + Send + Sync;
pub struct Turn {
    pub effort: String,
    pub plan: bool,
    pub yolo: bool,
    pub messages: Vec<Message>,
    pub usage: Usage,
    pub model: String,
    pub tool_calls: usize,
}
pub trait TurnSink: Send + Sync {
    /// Reject a known session conflict before tools can create side effects.
    fn check_tool_dispatch(&self) -> Result<(), String> {
        Ok(())
    }
    /// Some transports treat a truncated answer as an uncommitted request.
    fn skip_truncated(&self) -> bool {
        false
    }
    fn goal_active(&self) -> bool {
        false
    }
    /// Preserve transport deadlines separately from the user-facing error string.
    fn timed_out(&self) {}
    fn commit(&self, turn: Turn) -> Result<(), String>;
    fn prediction(&self, _text: &str) -> Result<(), String> {
        Ok(())
    }
}
#[derive(Clone)]
pub struct AgentConfig {
    pub lane: Lane,
    pub model: String,
    pub system_prompt: String,
    pub mode_label: String,
    pub max_tokens: i64,
    pub max_turns: i64,
    pub effort: String,
    pub safety_level: String,
    pub suggest: bool,
    pub auto_continue: bool,
    pub retry_backoff: Duration,
    pub hooks: hooks::Registry,
    pub tools: Option<ToolSession>,
    pub checkpoint: Option<Arc<CheckpointManager>>,
    pub session_id: Option<Arc<IdSource>>,
    pub image_loader: Option<Arc<ImageSource>>,
    pub file_resolver: Option<Arc<arbitrate_deepseek::OwnedFileResolver>>,
    pub sink: Option<Arc<dyn TurnSink>>,
    pub think_settings: Arc<RwLock<think::Settings>>,
}
impl AgentConfig {
    pub fn new(lane: Lane, model: impl Into<String>) -> Self {
        Self {
            lane,
            model: model.into(),
            system_prompt: String::new(),
            mode_label: String::new(),
            max_tokens: 0,
            max_turns: 200,
            effort: String::new(),
            safety_level: String::new(),
            suggest: true,
            auto_continue: false,
            retry_backoff: Duration::from_millis(500),
            hooks: hooks::Registry::default(),
            tools: None,
            checkpoint: None,
            session_id: None,
            image_loader: None,
            file_resolver: None,
            sink: None,
            think_settings: Arc::default(),
        }
    }
    fn sync_settings(&mut self) {
        if matches!(self.lane, Lane::DeepSeek(_)) {
            if self.model.is_empty() {
                self.model = arbitrate_deepseek::wire::MODEL_V41_FLASH.into();
            }
            *self.think_settings.write().unwrap() = think::Settings {
                model: self.model.clone(),
                effort: self.effort.clone(),
            };
        }
    }
    pub fn token_limit(&self) -> i64 {
        if self.max_tokens > 0 {
            self.max_tokens
        } else if matches!(self.lane, Lane::DeepSeek(_)) && self.effort == "max" {
            65536
        } else {
            16384
        }
    }
    fn reminder(&self) -> &'static str {
        let label = self
            .tools
            .as_ref()
            .map(|t| sysprompt::mode_label(t.bridge.policy.pref(), t.bridge.policy.workflow()))
            .unwrap_or(&self.mode_label);
        match label {
            "yolo" => "\n\n[Mode: yolo — write, edit, and bash are unrestricted.]",
            "plan" => {
                "\n\n[Mode: plan — read-only. Do not call write, edit, or bash; produce a plan instead.]"
            }
            "plan-analyze" => {
                "\n\n[Mode: plan-analyze — read context to define the problem and design a solution. Call propose(problem, steps) when you have enough context; use ask_user to clarify ambiguity. No writes until the user approves a plan.]"
            }
            "plan-execute" => {
                "\n\n[Mode: plan-execute — the user approved your plan. Execute it step by step, narrating progress in chat. If the user signals disagreement, first summarize what's already done in chat, then call propose() again to re-plan. Stay within the approved scope; if you need to do something the plan didn't cover, re-propose before doing it.]"
            }
            _ => "",
        }
    }
}
fn message(role: &str, content: String) -> Message {
    Message {
        role: role.into(),
        content,
        ..Message::default()
    }
}
fn initial(system: &str, history: Vec<Message>) -> Vec<Message> {
    (!system.is_empty())
        .then(|| message("system", system.into()))
        .into_iter()
        .chain(history.into_iter().filter(|m| m.role != "system"))
        .collect()
}
#[derive(Default)]
struct Transcript {
    messages: Vec<Message>,
    committed: usize,
}
#[derive(Default)]
struct Shared {
    commit_failed: std::sync::atomic::AtomicBool,
    predictable: std::sync::atomic::AtomicBool,
    turn_version: std::sync::atomic::AtomicU64,
    idle: tokio::sync::Notify,
    transcript: Mutex<Transcript>,
    active: Mutex<Option<Active>>,
    warnings: Mutex<Vec<hooks::ObserverFailure>>,
}
struct Active {
    events: mpsc::WeakSender<Event>,
    source: Arc<CancelSource>,
    detach: CancelSource,
}
// Normal cancellation still delivers paired events. Session shutdown can also
// detach the presentation channel while the running turn finishes committing.
#[derive(Clone)]
struct Output {
    sender: mpsc::Sender<Event>,
    detached: CancelSignal,
}
impl Output {
    async fn send(&self, event: Event) -> Result<(), mpsc::error::SendError<Event>> {
        tokio::select! {
            biased;
            _ = self.detached.cancelled() => Ok(()),
            result = self.sender.send(event) => result,
        }
    }
}
/// Owned snapshot prepared for lock-free background prediction outside `Agent`.
pub struct PredictionPrep {
    pub client: Arc<arbitrate_deepseek::Client>,
    pub history: Vec<Message>,
    pub turn_version: u64,
}

/// Lock-free cancellation, turn version, and idle synchronization handle cloned from [`Agent`].
#[derive(Clone)]
pub struct AgentControl {
    shared: Arc<Shared>,
}

impl AgentControl {
    pub fn cancel(&self) {
        if let Some(a) = self.shared.active.lock().unwrap().as_ref() {
            a.source.cancel();
        }
    }

    pub fn is_active(&self) -> bool {
        self.shared.active.lock().unwrap().is_some()
    }

    pub fn turn_version(&self) -> u64 {
        self.shared
            .turn_version
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub async fn wait_idle(&self) {
        loop {
            let notified = self.shared.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.is_active() {
                return;
            }
            notified.await;
        }
    }
}

pub struct Agent {
    pub(crate) cfg: AgentConfig,
    shared: Arc<Shared>,
    checkpoint_slot: Option<CheckpointSlot>,
    live_model: Option<Arc<RwLock<String>>>,
    pub(crate) child_lane: Option<Arc<RwLock<crate::subagent::LiveLane>>>,
}
impl Agent {
    /// Returns a lock-free handle for cancellation, turn version reads, and idle waits.
    pub fn control(&self) -> AgentControl {
        AgentControl {
            shared: self.shared.clone(),
        }
    }
    /// Checks prediction eligibility and prepares an owned history snapshot without holding
    /// `&mut Agent` across the remote prediction request.
    pub fn prepare_prediction(&self) -> Result<Option<PredictionPrep>, String> {
        self.idle()?;
        if self.is_commit_failed() {
            return Ok(None);
        }
        let Lane::DeepSeek(client) = &self.cfg.lane else {
            return Ok(None);
        };
        if !self.cfg.suggest
            || !self
                .shared
                .predictable
                .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            return Ok(None);
        }
        let (history, turn_version) = {
            let t = self.shared.transcript.lock().unwrap();
            (
                t.messages.clone(),
                self.shared
                    .turn_version
                    .load(std::sync::atomic::Ordering::Acquire),
            )
        };
        if !history.last().is_some_and(|m| {
            m.role == "assistant"
                && m.tool_calls.is_empty()
                && crate::suggester::should_predict(&m.content)
        }) {
            return Ok(None);
        }
        Ok(Some(PredictionPrep {
            client: client.clone(),
            history,
            turn_version,
        }))
    }

    /// Run only after consuming the terminal event and waiting for the prompt to close.
    pub async fn predict_next(&mut self, cancel: &CancelSignal) -> Result<String, String> {
        let Some(prep) = self.prepare_prediction()? else {
            return Ok(String::new());
        };
        let prediction = crate::suggester::Predictor::new(prep.client.as_ref().clone())
            .suggest(cancel, &prep.history)
            .await;
        if !prediction.is_empty() && !cancel.is_cancelled() {
            if let Some(sink) = self.cfg.sink.clone() {
                let text = prediction.clone();
                tokio::task::spawn_blocking(move || sink.prediction(&text))
                    .await
                    .map_err(|e| e.to_string())??;
            }
            self.attach_predicted_next(&prediction)?;
        }
        Ok(prediction)
    }
    pub async fn wait_idle(&self) {
        self.control().wait_idle().await;
    }
    pub fn new(mut cfg: AgentConfig, history: Vec<Message>) -> Self {
        cfg.sync_settings();
        if cfg.max_turns <= 0 {
            cfg.max_turns = 200;
        }
        let messages = initial(&cfg.system_prompt, history);
        let committed = messages.len();
        let shared = Arc::new(Shared {
            transcript: Mutex::new(Transcript {
                messages,
                committed,
            }),
            ..Shared::default()
        });
        Self {
            cfg,
            shared,
            checkpoint_slot: None,
            live_model: None,
            child_lane: None,
        }
    }
    pub(crate) fn set_checkpoint_slot(&mut self, slot: CheckpointSlot) {
        self.cfg.checkpoint = None;
        self.checkpoint_slot = Some(slot);
    }
    pub(crate) fn set_live_model_slot(&mut self, slot: Arc<RwLock<String>>) {
        *slot.write().unwrap() = self.cfg.model.clone();
        self.live_model = Some(slot);
    }
    pub fn is_commit_failed(&self) -> bool {
        self.shared
            .commit_failed
            .load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn turn_version(&self) -> u64 {
        self.shared
            .turn_version
            .load(std::sync::atomic::Ordering::Acquire)
    }
    pub(crate) fn bump_turn_version(&self) {
        self.shared
            .turn_version
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    /// Updates the system prompt while idle and rebuilds the leading system message
    /// without shifting the committed message boundary.
    pub fn set_system_prompt(&mut self, prompt: String) -> Result<(), String> {
        self.idle()?;
        self.cfg.system_prompt = prompt;
        let mut t = self.shared.transcript.lock().unwrap();
        let has_system = t.messages.first().is_some_and(|m| m.role == "system");
        if self.cfg.system_prompt.is_empty() {
            if has_system {
                t.messages.remove(0);
                t.committed = t.committed.saturating_sub(1);
            }
        } else if has_system {
            t.messages[0].content.clone_from(&self.cfg.system_prompt);
        } else {
            t.messages
                .insert(0, message("system", self.cfg.system_prompt.clone()));
            t.committed += 1;
        }
        Ok(())
    }
    pub fn messages(&self) -> Vec<Message> {
        self.shared.transcript.lock().unwrap().messages.clone()
    }
    pub fn take_warnings(&self) -> Vec<hooks::ObserverFailure> {
        std::mem::take(&mut *self.shared.warnings.lock().unwrap())
    }
    pub fn is_active(&self) -> bool {
        self.shared.active.lock().unwrap().is_some()
    }
    fn idle(&self) -> Result<(), String> {
        if self.is_active() {
            Err("agent: prompt in progress".into())
        } else {
            Ok(())
        }
    }
    pub fn cancel(&self) {
        if let Some(a) = self.shared.active.lock().unwrap().as_ref() {
            a.source.cancel();
        }
    }
    pub(crate) fn disconnect(&self) {
        if let Some(active) = self.shared.active.lock().unwrap().as_ref() {
            active.source.cancel();
            active.detach.cancel();
        }
    }
    pub fn attach_predicted_next(&mut self, text: &str) -> Result<(), String> {
        self.idle()?;
        if let Some(m) = self
            .shared
            .transcript
            .lock()
            .unwrap()
            .messages
            .iter_mut()
            .rev()
            .find(|m| m.role == "assistant" && m.tool_calls.is_empty())
        {
            m.predicted_next = text.into()
        }
        Ok(())
    }
    pub fn reset(&mut self, history: Vec<Message>) -> Result<(), String> {
        self.idle()?;
        self.shared
            .predictable
            .store(false, std::sync::atomic::Ordering::Release);
        let messages = initial(&self.cfg.system_prompt, history);
        let committed = messages.len();
        *self.shared.transcript.lock().unwrap() = Transcript {
            messages,
            committed,
        };
        self.bump_turn_version();
        Ok(())
    }
    pub fn set_mode_label(&mut self, label: &str) -> Result<(), String> {
        self.idle()?;
        self.cfg.mode_label = label.into();
        Ok(())
    }
    pub fn model(&self) -> &str {
        &self.cfg.model
    }
    pub fn effort(&self) -> &str {
        &self.cfg.effort
    }
    pub fn set_effort(&mut self, value: &str) -> Result<(), String> {
        self.idle()?;
        self.cfg.effort = value.into();
        self.cfg.sync_settings();
        self.update_child_lane();
        Ok(())
    }
    pub(crate) fn update_child_lane(&self) {
        if let Some(live) = &self.child_lane {
            *live.write().unwrap() = (&self.cfg).into();
        }
    }
    pub fn set_model(&mut self, model: &str) -> Result<(), String> {
        self.set_lane(self.cfg.lane.clone(), model)
    }
    pub fn set_lane(&mut self, lane: Lane, model: &str) -> Result<(), String> {
        self.idle()?;
        self.cfg.lane = lane;
        self.cfg.model = model.into();
        self.cfg.sync_settings();
        self.update_child_lane();
        if let Some(slot) = &self.live_model {
            *slot.write().unwrap() = self.cfg.model.clone();
        }
        Ok(())
    }
    pub async fn emit_event(&self, event: Event) {
        let tx = self.shared.active.lock().unwrap().as_ref().and_then(|a| {
            Some(Output {
                sender: a.events.upgrade()?,
                detached: a.detach.signal(),
            })
        });
        if let Some(tx) = tx {
            let _ = tx.send(event).await;
        }
    }
    pub fn prompt(
        &self,
        text: &str,
        cancel: CancelSignal,
    ) -> Result<mpsc::Receiver<Event>, String> {
        self.prompt_files(text, vec![], vec![], cancel)
    }
    pub fn prompt_files(
        &self,
        text: &str,
        images: Vec<ImagePart>,
        files: Vec<FilePart>,
        external: CancelSignal,
    ) -> Result<mpsc::Receiver<Event>, String> {
        let (tx, rx) = mpsc::channel(32);
        let (detach, detached) = CancelSource::new();
        let (source, cancel) = external.child();
        let source = Arc::new(source);
        {
            let mut slot = self.shared.active.lock().unwrap();
            if self
                .shared
                .commit_failed
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return Err("session must be reopened after a failed commit".into());
            }
            if slot.is_some() {
                return Err("agent: prompt in progress".into());
            }
            self.shared
                .predictable
                .store(false, std::sync::atomic::Ordering::Release);
            self.shared
                .turn_version
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            *slot = Some(Active {
                events: tx.downgrade(),
                detach,
                source: source.clone(),
            });
        }
        let run = Run {
            cfg: self.cfg.clone(),
            shared: self.shared.clone(),
            checkpoint_slot: self.checkpoint_slot.clone(),
            tx: Output {
                sender: tx,
                detached,
            },
            cancel,
        };
        let mut user = message("user", text.into());
        user.images = images;
        user.files = files;
        tokio::spawn(async move {
            let work = run.drive(user);
            tokio::pin!(work);
            tokio::select! {
                biased;
                _ = run.tx.sender.closed() => source.cancel(),
                _ = &mut work => return,
            }
            work.await;
        });
        Ok(rx)
    }
}
struct Run {
    cfg: AgentConfig,
    shared: Arc<Shared>,
    checkpoint_slot: Option<CheckpointSlot>,
    tx: Output,
    cancel: CancelSignal,
}
impl Drop for Run {
    fn drop(&mut self) {
        self.shared.active.lock().unwrap().take();
        self.shared.idle.notify_waiters();
    }
}
struct Frontier {
    start: usize,
    text: String,
}
impl Run {
    async fn send(&self, event: Event) {
        let _ = self.tx.send(event).await;
    }
    fn warn(&self, failures: Vec<hooks::ObserverFailure>) {
        self.shared.warnings.lock().unwrap().extend(failures);
    }
    fn history(&self) -> Vec<Message> {
        self.shared.transcript.lock().unwrap().messages.clone()
    }
    async fn drive(&self, user: Message) {
        let mut stop = hooks::StopEvent::default();
        match self.interact(user, &mut stop).await {
            Ok((usage, tool_calls)) => {
                if self.cancel.is_cancelled() {
                    stop.finish = "cancelled".into();
                    if let Some(t) = &self.cfg.tools {
                        t.bridge.interrupt();
                    }
                } else if stop.turns > 0 && stop.finish == "stop" {
                    self.shared
                        .predictable
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                self.send(Event::AgentEnd {
                    turns: stop.turns,
                    usage,
                    tool_calls,
                })
                .await;
            }
            Err(err) => {
                stop.finish = "error".into();
                self.send(Event::ErrorEvent { err }).await;
            }
        }
        self.warn(self.cfg.hooks.notify_stop(&stop, None).await);
    }
    async fn interact(
        &self,
        mut user: Message,
        stop: &mut hooks::StopEvent,
    ) -> Result<(Usage, usize), String> {
        let mut usage = Usage::default();
        let mut tool_calls = 0;
        if self.cancel.is_cancelled() {
            return Ok((usage, tool_calls));
        }
        let history = self.history();
        let prepared = self
            .cfg
            .hooks
            .apply_pre_prompt(
                hooks::PrePromptIn {
                    user_text: &user.content,
                    history: &history,
                },
                Some(&self.cancel),
            )
            .await
            .map_err(|e| e.to_string())?;
        let (text, prepend, commit) = prepared.into_parts();
        let frontier = Frontier {
            start: history.len(),
            text,
        };
        if self.cancel.is_cancelled() {
            return Ok((usage, tool_calls));
        }
        user.content = format!(
            "{}{}\n\n[Workflow: grep→read(offset,limit≤50). edit→read first.]",
            frontier.text,
            self.cfg.reminder()
        );
        self.shared
            .transcript
            .lock()
            .unwrap()
            .messages
            .extend(prepend.into_iter().chain([user]));
        commit.commit();
        self.send(Event::AgentStart).await;
        for index in 0..self.cfg.max_turns as usize {
            if self.cancel.is_cancelled() {
                break;
            }
            self.send(Event::TurnStart { index }).await;
            let active_cp = match &self.checkpoint_slot {
                Some(slot) => slot.read().unwrap().clone(),
                None => self.cfg.checkpoint.clone(),
            };
            if let Some(cp) = active_cp {
                cp.on_pre_turn();
            }
            let pre = hooks::PreTurnEvent {
                index,
                history: self.history(),
            };
            self.warn(
                self.cfg
                    .hooks
                    .notify_pre_turn(&pre, Some(&self.cancel))
                    .await,
            );
            let Some(turn) = self
                .request(&pre.history, (index == 0).then_some(&frontier))
                .await?
            else {
                break;
            };
            let count = turn.message.tool_calls.len();
            self.shared
                .transcript
                .lock()
                .unwrap()
                .messages
                .push(turn.message.clone());
            self.send(Event::MessageEnd {
                message: turn.message.clone(),
            })
            .await;
            if turn.finish == "length" {
                self.send(Event::ErrorEvent{err:format!("agent: response truncated (finish_reason=length, max_tokens={}) — use /compact to free context or ask me to continue",self.cfg.token_limit())}).await;
                if self
                    .cfg
                    .sink
                    .as_ref()
                    .is_some_and(|sink| sink.skip_truncated())
                {
                    // Keep the partial answer in context until a later successful commit.
                    stop.finish = turn.finish;
                    break;
                }
            }
            if count > 0 {
                if let Some(sink) = &self.cfg.sink
                    && let Err(error) = sink.check_tool_dispatch()
                {
                    self.shared
                        .commit_failed
                        .store(true, std::sync::atomic::Ordering::Release);
                    return Err(error);
                }
                self.dispatch(&turn.message.tool_calls).await;
            }
            let (messages, next_committed) = {
                let t = self.shared.transcript.lock().unwrap();
                (t.messages[t.committed..].to_vec(), t.messages.len())
            };
            if let Some(sink) = self.cfg.sink.clone() {
                let policy = self.cfg.tools.as_ref().map(|s| &s.bridge.policy);
                let batch = Turn {
                    messages,
                    usage: turn.usage,
                    model: self.cfg.model.clone(),
                    tool_calls: count,
                    effort: self.cfg.effort.clone(),
                    plan: policy.is_some_and(|p| {
                        p.workflow() != arbitrate_tools::permission::Workflow::None
                    }),
                    yolo: policy
                        .is_some_and(|p| p.pref() == arbitrate_tools::permission::Preference::Yolo),
                };
                let committed = tokio::task::spawn_blocking(move || sink.commit(batch))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r);
                if let Err(error) = committed {
                    self.shared
                        .commit_failed
                        .store(true, std::sync::atomic::Ordering::Release);
                    return Err(error);
                }
            }
            self.shared.transcript.lock().unwrap().committed = next_committed;
            self.shared
                .turn_version
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            usage += turn.usage;
            tool_calls += count;
            stop.turns += 1;
            stop.finish = turn.finish;
            self.send(Event::TurnEnd {
                index,
                usage: turn.usage,
                tool_calls: count,
            })
            .await;
            self.warn(
                self.cfg
                    .hooks
                    .notify_post_turn(
                        &hooks::PostTurnEvent {
                            index,
                            usage: turn.usage,
                            tool_calls: count,
                            finish: stop.finish.clone(),
                        },
                        Some(&self.cancel),
                    )
                    .await,
            );
            if self.cancel.is_cancelled() {
                break;
            }
            if count == 0 {
                if !(self.cfg.auto_continue
                    && stop.finish == "stop"
                    && index + 1 < self.cfg.max_turns as usize)
                {
                    break;
                }
                self.shared
                    .transcript
                    .lock()
                    .unwrap()
                    .messages
                    .push(message("user", format!("continue{}", self.cfg.reminder())));
            }
        }
        Ok((usage, tool_calls))
    }
}
