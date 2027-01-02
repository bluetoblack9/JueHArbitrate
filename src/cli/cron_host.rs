//! The CLI owns cancellation and live adapters. The scheduler has no agent dependency.
use super::headless;
use arbitrate_core::{config, paths::Paths};
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource},
    routines::{
        RoutineError,
        notify::platform_notifier,
        store::Store,
        tick::{TickOptions, tick},
        webhook::PushService,
    },
};
use std::sync::Arc;

pub(super) fn store(paths: &Paths) -> Arc<Store> {
    Arc::new(Store::new(paths.cron_jobs()))
}

pub(super) fn options(
    paths: &Paths,
    cancel: &CancelSignal,
    overrides: Option<TickOptions>,
) -> TickOptions {
    let service = match config::load_from(&paths.root().join(config::FILENAME)) {
        Ok(cfg) => PushService::new(&cfg.push_webhooks),
        Err(_) => {
            eprintln!("cron: could not load push configuration");
            None
        }
    };
    configure(paths, cancel, overrides, service.as_ref())
}

fn configure(
    paths: &Paths,
    cancel: &CancelSignal,
    overrides: Option<TickOptions>,
    service: Option<&PushService>,
) -> TickOptions {
    let mut opts = overrides.unwrap_or_default();
    opts.cron_dir = Some(paths.cron_dir());
    opts.notifier.get_or_insert_with(platform_notifier);
    if opts.webhook.is_none() {
        opts.webhook = service.map(|s| s.dispatcher(cancel.clone()));
    }
    opts
}

pub(super) async fn with_signals<F, Fut>(action: F) -> Result<(), String>
where
    F: FnOnce(CancelSignal) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    headless::signal_scope(|source| action(source.signal())).await?
}

pub(super) fn notifier(service: &PushService, cancel: &CancelSignal) -> headless::Notifier {
    let dispatcher = service.dispatcher(cancel.clone());
    Arc::new(move |notice| {
        let delivery = dispatcher(notice.event, notice.title, notice.body);
        Box::pin(async move {
            delivery.await;
            Ok(())
        })
    })
}

/// One scan per invocation. Cancellation flows down from the process, never from a turn.
pub(super) struct Startup {
    stop: CancelSource,
    task:
        tokio::task::JoinHandle<Result<arbitrate_tools::routines::tick::TickResult, RoutineError>>,
}

impl Startup {
    pub(super) fn start(
        paths: &Paths,
        parent: &CancelSignal,
        overrides: Option<TickOptions>,
        service: Option<&PushService>,
    ) -> Self {
        let (stop, cancel) = parent.child();
        let opts = configure(paths, &cancel, overrides, service);
        let task = tokio::spawn(tick(store(paths), opts, Some(cancel)));
        Self { stop, task }
    }

    pub(super) async fn finish(self) {
        self.stop.cancel();
        match self.task.await {
            Ok(Ok(_) | Err(RoutineError::Cancelled { .. })) => {}
            Ok(Err(err)) => eprintln!("cron auto-tick: {err}"),
            Err(err) => eprintln!("cron auto-tick task: {err}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrate_tools::routines::notify::SpeakerDispatcher;

    #[test]
    fn speaker_is_opt_in_and_preserved_by_host() {
        let paths = Paths::from_root("unused");
        let (_stop, cancel) = CancelSource::new();
        assert!(configure(&paths, &cancel, None, None).speaker.is_none());
        let speaker: SpeakerDispatcher = Arc::new(|_, _, _| {});
        let opts = TickOptions {
            speaker: Some(speaker.clone()),
            ..Default::default()
        };
        let configured = configure(&paths, &cancel, Some(opts), None);
        assert!(Arc::ptr_eq(&configured.speaker.unwrap(), &speaker));
    }
}
