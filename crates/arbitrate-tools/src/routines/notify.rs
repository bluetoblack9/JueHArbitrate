//! Desktop notifications and optional webhook and speech callbacks for terminal events.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use super::job::{NotifyPolicy, Status};

/// Best-effort OS notification slot `(title, body)`.
pub type Notifier = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;

/// Best-effort webhook push slot `(event, title, body)` independent of `Job.notify`.
pub type WebhookDispatcher =
    Arc<dyn Fn(String, String, String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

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

/// No-op OS notifier for hosts that do not install a desktop backend.
pub fn noop_notifier() -> Notifier {
    Arc::new(|_, _| Ok(()))
}

/// Selects the native desktop backend for this process.
pub fn platform_notifier() -> Notifier {
    #[cfg(target_os = "macos")]
    {
        const SCRIPT: &str = "on run argv\n  display notification (item 2 of argv) with title (item 1 of argv)\nend run";
        desktop_notifier("osascript", &["-e", SCRIPT, "--"])
    }
    #[cfg(target_os = "linux")]
    {
        if ["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
        {
            return desktop_notifier("notify-send", &["--"]);
        }
        noop_notifier()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    noop_notifier()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn desktop_notifier(program: &'static str, args: &'static [&'static str]) -> Notifier {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    Arc::new(move |title, body| {
        let mut child = Command::new(program)
            .args(args)
            .arg(truncate(title, 256).as_ref())
            .arg(truncate(body, 4096).as_ref())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("{program}: could not launch: {err}"))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => return Err(format!("{program}: {status}")),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(match result {
                        Err(err) => format!("{program}: could not wait: {err}"),
                        _ => format!("{program}: timed out"),
                    });
                }
            }
        }
    })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn truncate(text: &str, limit: usize) -> std::borrow::Cow<'_, str> {
    if text.len() <= limit {
        return text.into();
    }
    let mut end = limit - '…'.len_utf8();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end]).into()
}

/// Waits for terminal callbacks in desktop, webhook, speech order.
/// The failure of any one channel leaves the rest of the dispatch intact.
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
    if notify_enabled && let Some(notify) = notifier {
        let title = title.clone();
        let body = body.clone();
        match tokio::task::spawn_blocking(move || notify(&title, &body)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => eprintln!("routines: desktop notification failed: {err}"),
            Err(_) => eprintln!("routines: desktop notification task failed"),
        }
    }
    if let Some(dispatch) = webhook {
        let (event, title, body) = (event.clone(), title.clone(), body.clone());
        let mut task = tokio::task::JoinSet::new();
        task.spawn(async move { dispatch(event, title, body).await });
        if task.join_next().await.is_some_and(|result| result.is_err()) {
            eprintln!("routines: webhook dispatcher task failed");
        }
    }
    if let Some(dispatch) = speaker {
        // The synchronous speech bridge may wait on the host's own DNS and
        // file workers. Never spend the last host blocking slot waiting for them.
        // Only the blocking pool is used here, no nested async event loop.
        static CALLBACKS: std::sync::LazyLock<std::io::Result<tokio::runtime::Runtime>> =
            std::sync::LazyLock::new(|| {
                tokio::runtime::Builder::new_current_thread()
                    .thread_name("routine-speaker")
                    .build()
            });
        let pool = match &*CALLBACKS {
            Ok(pool) => pool,
            Err(error) => {
                eprintln!("routines: speaker worker unavailable: {error}");
                return;
            }
        };
        let host = tokio::runtime::Handle::current();
        let task = pool.spawn_blocking(move || {
            let _guard = host.enter();
            dispatch(&event, &title, &body);
        });
        if task.await.is_err() {
            eprintln!("routines: speaker dispatcher task failed");
        }
    }
}
