//! SessionStart observer registered only after the root project's GC hook.
use crate::{
    Lane,
    dream::{DreamInput, Dreamer, load_projects, maintain_soul},
    hooks::{HookFuture, Observer, SessionStartEvent},
    subagent::LiveLane,
};
use arbitrate_core::paths::Paths;
use arbitrate_state::memory::{DreamState, auto_dream_enabled};
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource},
    tools::memorytool::ClockFn,
};
use std::sync::{Arc, Mutex, RwLock};
use tokio::task::{JoinHandle, spawn_blocking};

pub(crate) struct AutoDream {
    paths: Arc<Paths>,
    live: Arc<RwLock<LiveLane>>,
    clock: ClockFn,
    jobs: Mutex<Vec<(CancelSource, JoinHandle<()>)>>,
}

impl AutoDream {
    pub(crate) fn new(paths: &Paths, live: Arc<RwLock<LiveLane>>, clock: ClockFn) -> Self {
        Self {
            paths: Arc::new(Paths::from_root(paths.root())),
            live,
            clock,
            jobs: Mutex::default(),
        }
    }
    pub(crate) async fn shutdown(&self) {
        let jobs = std::mem::take(&mut *self.jobs.lock().unwrap());
        for (source, _) in &jobs {
            source.cancel();
        }
        for (_, job) in jobs {
            let _ = job.await;
        }
    }
}
impl Drop for AutoDream {
    fn drop(&mut self) {
        for (source, _) in self.jobs.get_mut().unwrap_or_else(|e| e.into_inner()) {
            source.cancel();
        }
    }
}

fn advance(paths: &Paths, now: i64) -> bool {
    // Serialize the read-modify-write across root sessions in this process.
    static CADENCE: Mutex<()> = Mutex::new(());
    let _guard = CADENCE.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(mut state) = DreamState::load(paths) else {
        return false;
    };
    state.sessions_since_dream = state.sessions_since_dream.saturating_add(1);
    let due = state.is_due(now).due;
    if due {
        state.sessions_since_dream = 0;
        state.last_dream_at = Some(now);
    }
    let _ = state.save(paths);
    due
}

impl Observer<SessionStartEvent> for AutoDream {
    fn observe<'a>(
        &'a self,
        _: &'a SessionStartEvent,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            if !auto_dream_enabled() || cancel.is_some_and(CancelSignal::is_cancelled) {
                return;
            }
            // A provider switch may precede /new. Take one snapshot for this start.
            let client = match &self.live.read().unwrap().lane {
                Lane::DeepSeek(client) => client.clone(),
                Lane::Provider(_) => return,
            };
            let paths = self.paths.clone();
            let now = (self.clock)();
            if !spawn_blocking(move || advance(&paths, now))
                .await
                .unwrap_or(false)
            {
                return;
            }
            let (source, signal) = cancel.map_or_else(CancelSource::new, CancelSignal::child);
            let mut jobs = self.jobs.lock().unwrap();
            jobs.retain(|(_, job)| !job.is_finished());
            jobs.push((
                source,
                tokio::spawn(run(
                    self.paths.clone(),
                    Dreamer::new(client),
                    self.clock.clone(),
                    signal,
                )),
            ));
        })
    }
}

async fn run(paths: Arc<Paths>, dreamer: Dreamer, clock: ClockFn, cancel: CancelSignal) {
    let root = paths.clone();
    let Ok(Ok(mut projects)) = spawn_blocking(move || load_projects(&root)).await else {
        return;
    };
    if projects.len() < 2 {
        return;
    }
    projects.retain(|p| !p.entries.is_empty());
    if projects.is_empty() {
        return;
    }
    let input = DreamInput {
        projects,
        sessions: vec![],
    };
    if let Ok(candidates) = dreamer.dream(&input, &cancel).await
        && !candidates.is_empty()
    {
        let _ = spawn_blocking(move || maintain_soul(&paths, &candidates, clock(), &cancel)).await;
    }
}
