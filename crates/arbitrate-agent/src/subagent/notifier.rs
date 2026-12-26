//! PrePrompt hook delivering completed background subagent summaries into the parent conversation.

use std::sync::Arc;

use arbitrate_tools::cancel::CancelSignal;

use super::Manager;
use crate::hooks::{HookError, HookFuture, PrePromptHook, PrePromptIn, PrePromptOut};

/// One completed/failed/killed/orphaned background subagent notice waiting for parent turn delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundNotice {
    pub sub_sid: String,
    pub parent_sid: String,
    pub generation: u64,
    pub description: String,
    pub status: String,
    pub summary: String,
}

/// Parent-only [`PrePromptHook`] that prepends pending background subagent summaries
/// wrapped in `<context>…</context>` and commits delivery in [`PrePromptOut::on_commit`].
pub struct Notifier {
    manager: Arc<Manager>,
}

impl Notifier {
    pub fn new(manager: Arc<Manager>) -> Self {
        Self { manager }
    }
}

impl PrePromptHook for Notifier {
    fn inherit_in_subagent(&self) -> bool {
        false
    }

    fn on_pre_prompt<'a>(
        &'a self,
        _input: PrePromptIn<'a>,
        _cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PrePromptOut, HookError>> {
        Box::pin(async move {
            let (generation, notices) = self.manager.snapshot_pending_for_delivery();
            if notices.is_empty() {
                return Ok(PrePromptOut::default());
            }
            let prepend = notices
                .iter()
                .map(|nt| format!("<context>\n{}\n</context>", nt.summary.trim()))
                .collect();
            let sids: Vec<String> = notices.into_iter().map(|nt| nt.sub_sid).collect();
            let manager = self.manager.clone();
            Ok(PrePromptOut {
                user_text: String::new(),
                prepend,
                on_commit: Some(Box::new(move || {
                    manager.commit_notified(sids, generation);
                })),
            })
        })
    }
}
