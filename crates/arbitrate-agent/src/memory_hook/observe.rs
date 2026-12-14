use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arbitrate_state::memory::{Entry, MemoryError, ObservationWrite, ProjectMemory};
use arbitrate_tools::cancel::{CancelSignal, CancelSource, ExecContext};
use arbitrate_tools::tools::memorytool::{ClockFn, commit_observation};
use tokio::sync::{Notify, mpsc};

use crate::distill::{Distiller, FilterDecision};

use super::lock;

const FILTER_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
pub struct ObserveResult {
    pub name: String,
    pub tagline: String,
    pub outcome: ObserveOutcome,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ObserveOutcome {
    Saved,
    Confirmed,
    WriteError(String),
}

pub(super) struct ObserveQueue {
    project: Arc<ProjectMemory>,
    distiller: Arc<Distiller>,
    clock: ClockFn,
    max: usize,
    results: Option<mpsc::Sender<ObserveResult>>,
    session: Mutex<Option<Arc<ObserveSession>>>,
}

impl ObserveQueue {
    pub(super) fn new(
        project: Arc<ProjectMemory>,
        distiller: Arc<Distiller>,
        clock: ClockFn,
        max: usize,
        results: Option<mpsc::Sender<ObserveResult>>,
    ) -> Self {
        Self {
            project,
            distiller,
            clock,
            max,
            results,
            session: Mutex::default(),
        }
    }

    pub(super) fn start(&self) {
        *lock(&self.session) = Some(Arc::new(ObserveSession::new()));
    }

    pub(super) fn enqueue(self: &Arc<Self>, ctx: &ExecContext, entry: Entry) {
        let Some(session) = lock(&self.session).clone() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(claim) = session.claim(&entry, self.max) else {
            return;
        };
        let queue = self.clone();
        let ctx = ctx.clone();
        runtime.spawn(async move {
            let mut claim = claim;
            let outcome = queue
                .filter_and_commit(ctx, entry, &claim.session.signal)
                .await;
            claim.release(outcome, queue.results.as_ref());
        });
    }

    async fn filter_and_commit(
        &self,
        ctx: ExecContext,
        entry: Entry,
        session: &CancelSignal,
    ) -> Option<ObserveOutcome> {
        if session.is_cancelled() || ctx.is_cancelled() {
            return None;
        }
        let existing = self.project.entries();
        if existing
            .iter()
            .any(|old| old.name == entry.name && !old.auto_sourced)
        {
            return Some(ObserveOutcome::Confirmed);
        }
        let filtered = tokio::select! {
            biased;
            () = session.cancelled() => return None,
            () = ctx.cancelled() => return None,
            filtered = tokio::time::timeout(FILTER_TIMEOUT, self.distiller.filter(&existing, &entry, session)) => {
                filtered.ok()?.ok()?
            }
        };
        if filtered.decision != FilterDecision::Accept {
            return None;
        }
        let project = self.project.clone();
        let session = session.clone();
        let clock = self.clock.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            commit_observation(&project, &ctx, &session, entry, clock())
        })
        .await;
        match outcome {
            Ok(Ok(ObservationWrite::Saved)) => Some(ObserveOutcome::Saved),
            Ok(Ok(ObservationWrite::Confirmed)) => Some(ObserveOutcome::Confirmed),
            Ok(Ok(ObservationWrite::Skipped)) => None,
            Ok(Err(error)) => Some(ObserveOutcome::WriteError(error.to_string())),
            Err(error) => Some(ObserveOutcome::WriteError(error.to_string())),
        }
    }

    pub(super) async fn finish(&self) -> Result<(), MemoryError> {
        let Some(session) = lock(&self.session).clone() else {
            return Ok(());
        };
        session.close();
        let (seen, saved) = session.drain().await;
        let result = self
            .project
            .record_observe_session(seen, saved, (self.clock)());
        *lock(&self.session) = None;
        result
    }
}

struct ObserveSession {
    cancel: CancelSource,
    signal: CancelSignal,
    work: Mutex<Work>,
    drained: Notify,
}

#[derive(Default)]
struct Work {
    closed: bool,
    names: HashSet<String>,
    seen: u64,
    saved: u64,
}

impl ObserveSession {
    fn new() -> Self {
        let (cancel, signal) = CancelSource::new();
        Self {
            cancel,
            signal,
            work: Mutex::default(),
            drained: Notify::new(),
        }
    }

    fn claim(self: &Arc<Self>, entry: &Entry, max: usize) -> Option<Claim> {
        let mut work = lock(&self.work);
        if work.closed || work.seen >= max as u64 || !work.names.insert(entry.name.clone()) {
            return None;
        }
        work.seen += 1;
        Some(Claim {
            session: self.clone(),
            candidate: Some((entry.name.clone(), entry.tagline.clone())),
        })
    }

    fn close(&self) {
        let mut work = lock(&self.work);
        work.closed = true;
        self.cancel.cancel();
    }

    async fn drain(&self) -> (u64, u64) {
        loop {
            let notified = self.drained.notified();
            {
                let work = lock(&self.work);
                if work.names.is_empty() {
                    return (work.seen, work.saved);
                }
            }
            notified.await;
        }
    }
}

struct Claim {
    session: Arc<ObserveSession>,
    candidate: Option<(String, String)>,
}

impl Claim {
    fn release(
        &mut self,
        outcome: Option<ObserveOutcome>,
        results: Option<&mpsc::Sender<ObserveResult>>,
    ) {
        let Some((name, tagline)) = self.candidate.take() else {
            return;
        };
        let mut work = lock(&self.session.work);
        if outcome == Some(ObserveOutcome::Saved) {
            work.saved += 1;
        }
        work.names.remove(&name);
        if let (Some(result), Some(outcome)) = (results, outcome) {
            let _ = result.try_send(ObserveResult {
                name,
                tagline,
                outcome,
            });
        }
        if work.names.is_empty() {
            self.session.drained.notify_one();
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.release(None, None);
    }
}
