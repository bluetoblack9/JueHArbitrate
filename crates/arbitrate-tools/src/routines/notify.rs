//! Decoupled notification, webhook, and speaker callback slots (real backends live in Plan 6 / M5).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use super::job::{NotifyPolicy, Status};

/// Best-effort OS notification slot `(title, body)`.
pub type Notifier = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;

/// Best-effort webhook push slot `(event, title, body)` independent of `Job.notify`.
pub type WebhookDispatcher = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

/// Best-effort speech broadcast slot `(event, title, body)` independent of `Job.notify`.
pub type SpeakerDispatcher = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

/// Evaluates whether an OS notification should fire for `(policy, status)`.
pub fn should_notify(policy: NotifyPolicy, status: Status) -> bool {
    match policy {
        NotifyPolicy::Always => true,
        NotifyPolicy::OnFailure => status != Status::Completed,
        NotifyPolicy::Never => false,
    }
}

/// Default no-op OS notifier used until Plan 6 wires platform backends.
pub fn noop_notifier() -> Notifier {
    Arc::new(|_, _| Ok(()))
}

/// Synchronously runs terminal notification callbacks in `spawn_blocking` with per-channel
/// `catch_unwind` isolation so short-lived ticks never drop notifications or panic-abort.
#[allow(clippy::too_many_arguments)]
pub async fn dispatch_terminal_notifications(
    notifier: Option<Notifier>,
    notify_enabled: bool,
    webhook: Option<WebhookDispatcher>,
    speaker: Option<SpeakerDispatcher>,
    event: String,
    title: String,
    body: String,
) {
    let has_notifier = notify_enabled && notifier.is_some();
    if !has_notifier && webhook.is_none() && speaker.is_none() {
        return;
    }

    let _ = tokio::task::spawn_blocking(move || {
        if notify_enabled && let Some(notify) = notifier {
            match catch_unwind(AssertUnwindSafe(|| notify(&title, &body))) {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    eprintln!("routines: notify failed for {title}: {err}");
                }
                Err(_) => {
                    eprintln!("routines: notifier panicked for {title}");
                }
            }
        }
        if let Some(dispatch) = webhook
            && catch_unwind(AssertUnwindSafe(|| dispatch(&event, &title, &body))).is_err()
        {
            eprintln!("routines: webhook dispatcher panicked for {event}");
        }
        if let Some(dispatch) = speaker
            && catch_unwind(AssertUnwindSafe(|| dispatch(&event, &title, &body))).is_err()
        {
            eprintln!("routines: speaker dispatcher panicked for {event}");
        }
    })
    .await;
}
