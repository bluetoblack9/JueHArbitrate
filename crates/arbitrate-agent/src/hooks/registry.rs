use std::error::Error;
use std::fmt;
use std::future::{Future, poll_fn};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::task::Poll;

use arbitrate_core::types::{Message, Usage};
use arbitrate_tools::cancel::CancelSignal;

pub type HookFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type HookError = Box<dyn Error + Send + Sync>;
type Commit = Box<dyn FnOnce() + Send>;

#[derive(Clone, Copy)]
pub struct PrePromptIn<'a> {
    pub user_text: &'a str,
    pub history: &'a [Message],
}

#[derive(Default)]
pub struct PrePromptOut {
    /// Empty text preserves the effective text from the preceding decorator.
    pub user_text: String,
    /// These blocks are appended as user-role messages before the user input.
    pub prepend: Vec<String>,
    /// Called only after the complete prepared frontier has been appended.
    pub on_commit: Option<Commit>,
}

pub struct PreparedPrompt {
    user_text: String,
    prepend: Vec<Message>,
    commit: PromptCommit,
}

impl PreparedPrompt {
    pub fn into_parts(self) -> (String, Vec<Message>, PromptCommit) {
        (self.user_text, self.prepend, self.commit)
    }
}

#[derive(Default)]
pub struct PromptCommit(Vec<Commit>);

impl PromptCommit {
    pub fn commit(self) {
        for commit in self.0 {
            commit();
        }
    }
}

pub trait PrePromptHook: Send + Sync {
    /// Hooks that consume a parent session's private state opt out of inheritance.
    fn inherit_in_subagent(&self) -> bool {
        true
    }

    fn on_pre_prompt<'a>(
        &'a self,
        input: PrePromptIn<'a>,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PrePromptOut, HookError>>;
}

#[derive(Clone, Copy)]
pub struct PreToolUseIn<'a> {
    pub call_id: &'a str,
    pub name: &'a str,
    pub args: &'a str,
}

#[derive(Default)]
pub struct PreToolUseOut {
    pub deny: String,
    pub args: Option<String>,
}

pub trait PreToolUseHook: Send + Sync {
    fn on_pre_tool_use<'a>(
        &'a self,
        input: PreToolUseIn<'a>,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PreToolUseOut, HookError>>;
}

pub trait Observer<E>: Send + Sync {
    fn observe<'a>(&'a self, event: &'a E, cancel: Option<&'a CancelSignal>) -> HookFuture<'a, ()>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreTurnEvent {
    pub index: usize,
    pub history: Vec<Message>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PostTurnEvent {
    pub index: usize,
    pub usage: Usage,
    pub tool_calls: usize,
    pub finish: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PostToolUseEvent {
    pub call_id: String,
    pub name: String,
    pub args: String,
    pub result: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionStartEvent {
    pub id: String,
    pub model: String,
    pub cwd: PathBuf,
    pub resumed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionEndEvent {
    pub id: String,
    pub turns: usize,
    pub tool_calls: usize,
    pub usage: Usage,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentStartEvent {
    pub sid: String,
    pub kind: String,
    pub description: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentStopEvent {
    pub sid: String,
    pub kind: String,
    pub description: String,
    pub status: String,
    pub turns: usize,
    pub tokens: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StopEvent {
    pub turns: usize,
    pub finish: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreCompactEvent {
    pub trigger: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationEvent {
    pub kind: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    PrePrompt,
    PreToolUse,
    PreTurn,
    PostTurn,
    PostToolUse,
    SessionStart,
    SessionEnd,
    SubagentStart,
    SubagentStop,
    Stop,
    PreCompact,
    Notification,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HookId(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObserverFailure {
    pub slot: Slot,
    pub name: String,
    pub message: String,
}

static NEXT_HOOK_ID: AtomicU64 = AtomicU64::new(1);

struct Entry<H: ?Sized> {
    id: HookId,
    name: String,
    hook: Arc<H>,
}

impl<H: ?Sized> Clone for Entry<H> {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            name: self.name.clone(),
            hook: Arc::clone(&self.hook),
        }
    }
}

fn register<H: ?Sized>(entries: &mut Vec<Entry<H>>, name: String, hook: Arc<H>) -> HookId {
    let id = HookId(NEXT_HOOK_ID.fetch_add(1, Ordering::Relaxed));
    entries.push(Entry { id, name, hook });
    id
}

fn names<H: ?Sized>(entries: &[Entry<H>]) -> Vec<&str> {
    entries.iter().map(|entry| entry.name.as_str()).collect()
}

macro_rules! observer_slots {
    ($(($field:ident, $register:ident, $notify:ident, $slot:ident, $event:ty)),+ $(,)?) => {
        /// Session-scoped typed dispatch in registration order.
        #[derive(Clone, Default)]
        pub struct Registry {
            pre_prompt: Vec<Entry<dyn PrePromptHook>>,
            pre_tool_use: Vec<Entry<dyn PreToolUseHook>>,
            $($field: Vec<Entry<dyn Observer<$event>>>,)+
        }

        impl Registry {
            /// Names registered for the given slot, in dispatch order.
            pub fn names(&self, slot: Slot) -> Vec<&str> {
                match slot {
                    Slot::PrePrompt => names(&self.pre_prompt),
                    Slot::PreToolUse => names(&self.pre_tool_use),
                    $(Slot::$slot => names(&self.$field),)+
                }
            }

            /// Snapshot the registrations while omitting the selected entry.
            pub fn clone_without(&self, exclude: HookId) -> Self {
                let mut snapshot = self.clone();
                snapshot.pre_prompt.retain(|entry| entry.id != exclude);
                snapshot.pre_tool_use.retain(|entry| entry.id != exclude);
                $(snapshot.$field.retain(|entry| entry.id != exclude);)+
                snapshot
            }

            $(
                pub fn $register(&mut self, name: impl Into<String>, hook: Arc<dyn Observer<$event>>) -> HookId {
                    register(&mut self.$field, name.into(), hook)
                }

                pub async fn $notify(&self, event: &$event, cancel: Option<&CancelSignal>) -> Vec<ObserverFailure> {
                    notify(&self.$field, Slot::$slot, event, cancel).await
                }
            )+
        }
    }
}

observer_slots!(
    (
        pre_turn,
        register_pre_turn,
        notify_pre_turn,
        PreTurn,
        PreTurnEvent
    ),
    (
        post_turn,
        register_post_turn,
        notify_post_turn,
        PostTurn,
        PostTurnEvent
    ),
    (
        post_tool_use,
        register_post_tool_use,
        notify_post_tool_use,
        PostToolUse,
        PostToolUseEvent
    ),
    (
        session_start,
        register_session_start,
        notify_session_start,
        SessionStart,
        SessionStartEvent
    ),
    (
        session_end,
        register_session_end,
        notify_session_end,
        SessionEnd,
        SessionEndEvent
    ),
    (
        subagent_start,
        register_subagent_start,
        notify_subagent_start,
        SubagentStart,
        SubagentStartEvent
    ),
    (
        subagent_stop,
        register_subagent_stop,
        notify_subagent_stop,
        SubagentStop,
        SubagentStopEvent
    ),
    (stop, register_stop, notify_stop, Stop, StopEvent),
    (
        pre_compact,
        register_pre_compact,
        notify_pre_compact,
        PreCompact,
        PreCompactEvent
    ),
    (
        notification,
        register_notification,
        notify_notification,
        Notification,
        NotificationEvent
    ),
);

impl Registry {
    pub(crate) fn clone_for_subagent(&self) -> Self {
        let mut snapshot = self.clone();
        snapshot
            .pre_prompt
            .retain(|entry| entry.hook.inherit_in_subagent());
        snapshot
    }

    pub(crate) fn prepend_prompt_hook(&mut self, name: &str, hook: Arc<dyn PrePromptHook>) {
        self.register_pre_prompt(name, hook);
        self.pre_prompt.rotate_right(1);
    }

    pub fn register_pre_prompt(
        &mut self,
        name: impl Into<String>,
        hook: Arc<dyn PrePromptHook>,
    ) -> HookId {
        register(&mut self.pre_prompt, name.into(), hook)
    }

    pub fn register_pre_tool_use(
        &mut self,
        name: impl Into<String>,
        hook: Arc<dyn PreToolUseHook>,
    ) -> HookId {
        register(&mut self.pre_tool_use, name.into(), hook)
    }

    /// Prepares the append-only frontier. Its commit callbacks become available
    /// only once every decorator has completed successfully.
    pub async fn apply_pre_prompt(
        &self,
        input: PrePromptIn<'_>,
        cancel: Option<&CancelSignal>,
    ) -> Result<PreparedPrompt, HookError> {
        let mut prepared = PreparedPrompt {
            user_text: input.user_text.into(),
            prepend: Vec::new(),
            commit: PromptCommit::default(),
        };
        for entry in &self.pre_prompt {
            let current = PrePromptIn {
                user_text: &prepared.user_text,
                ..input
            };
            let out = entry
                .hook
                .on_pre_prompt(current, cancel)
                .await
                .map_err(|cause| decorator_error(Slot::PrePrompt, &entry.name, cause))?;
            if !out.user_text.is_empty() {
                prepared.user_text = out.user_text;
            }
            prepared
                .prepend
                .extend(out.prepend.into_iter().map(|content| Message {
                    role: "user".into(),
                    content,
                    ..Message::default()
                }));
            prepared.commit.0.extend(out.on_commit);
        }
        Ok(prepared)
    }

    pub async fn apply_pre_tool_use(
        &self,
        input: PreToolUseIn<'_>,
        cancel: Option<&CancelSignal>,
    ) -> Result<PreToolUseOut, HookError> {
        let mut args = None;
        for entry in &self.pre_tool_use {
            let current = PreToolUseIn {
                args: args.as_deref().unwrap_or(input.args),
                ..input
            };
            let out = entry
                .hook
                .on_pre_tool_use(current, cancel)
                .await
                .map_err(|cause| decorator_error(Slot::PreToolUse, &entry.name, cause))?;
            if !out.deny.is_empty() {
                return Ok(PreToolUseOut {
                    deny: out.deny,
                    args: None,
                });
            }
            if out.args.is_some() {
                args = out.args;
            }
        }
        Ok(PreToolUseOut {
            deny: String::new(),
            args,
        })
    }
}

#[derive(Debug)]
struct DecoratorError {
    slot: Slot,
    name: String,
    cause: HookError,
}

impl fmt::Display for DecoratorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} hook {:?}: {}", self.slot, self.name, self.cause)
    }
}

impl Error for DecoratorError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

fn decorator_error(slot: Slot, name: &str, cause: HookError) -> HookError {
    Box::new(DecoratorError {
        slot,
        name: name.into(),
        cause,
    })
}

async fn notify<E: Sync>(
    entries: &[Entry<dyn Observer<E>>],
    slot: Slot,
    event: &E,
    cancel: Option<&CancelSignal>,
) -> Vec<ObserverFailure> {
    let mut failures = Vec::new();
    for entry in entries {
        let observed = catch_unwind(AssertUnwindSafe(|| entry.hook.observe(event, cancel)));
        let outcome = match observed {
            Ok(mut pending) => {
                poll_fn(
                    |cx| match catch_unwind(AssertUnwindSafe(|| pending.as_mut().poll(cx))) {
                        Ok(Poll::Pending) => Poll::Pending,
                        Ok(Poll::Ready(())) => Poll::Ready(Ok(())),
                        Err(payload) => Poll::Ready(Err(payload)),
                    },
                )
                .await
            }
            Err(payload) => Err(payload),
        };
        if let Err(payload) = outcome {
            let message = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("observer panicked");
            failures.push(ObserverFailure {
                slot,
                name: entry.name.clone(),
                message: message.into(),
            });
        }
    }
    failures
}
