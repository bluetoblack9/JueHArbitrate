//! Project cadence and lifetime of the unattended session-start batch.
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use arbitrate_state::{
    memory::ProjectMemory,
    session::{Session, SessionError, SessionInfo, Store},
    skill_distill_state::SkillDistillState,
    skillmgr::DraftStore,
    skillstats::StatsWriter,
};
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource},
    tools::SkillSetSlot,
};
use tokio::task::{JoinHandle, spawn_blocking};

use super::{Distiller, batch::Batch};
use crate::hooks::{HookFuture, Observer, SessionStartEvent};

pub const ENV_AUTO_SKILL_DISTILL: &str = "SEEK_AUTO_SKILL_DISTILL";
pub const ENV_SKILL_DISTILL_MODEL: &str = "SEEK_SKILL_DISTILL_MODEL";

pub fn auto_enabled_from(value: Option<&str>) -> bool {
    matches!(
        value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Root sessions in ascending (updated_at, id) order, then a strict read with no recovery.
pub trait SessionReader: Send + Sync {
    fn list_project(&self, project_id: &str) -> Result<Vec<SessionInfo>, SessionError>;
    fn load(&self, id: &str) -> Result<Session, SessionError>;
}
impl SessionReader for Store {
    fn list_project(&self, project_id: &str) -> Result<Vec<SessionInfo>, SessionError> {
        Store::list_project(self, project_id)
    }
    fn load(&self, id: &str) -> Result<Session, SessionError> {
        Store::load(self, id).map(|out| out.session)
    }
}

pub struct AutoOptions {
    pub project_id: String,
    pub project_dir: PathBuf,
    pub distiller: Arc<Distiller>,
    pub sessions: Arc<dyn SessionReader>,
    pub drafts: Arc<DraftStore>,
    pub stats: Option<Arc<StatsWriter>>,
    pub skills: SkillSetSlot,
    pub memory: Option<Arc<ProjectMemory>>,
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    pub warnings: Arc<Mutex<Vec<String>>>,
}

pub struct AutoHook {
    options: Arc<AutoOptions>,
    scheduler: Scheduler,
}

impl AutoHook {
    pub fn new(options: AutoOptions) -> Self {
        Self {
            options: Arc::new(options),
            scheduler: Scheduler::default(),
        }
    }

    pub async fn is_running(&self) -> bool {
        self.scheduler.0.lock().await.running()
    }

    pub async fn shutdown(&self) {
        self.scheduler.shutdown().await;
    }
}

impl Observer<SessionStartEvent> for AutoHook {
    fn observe<'a>(
        &'a self,
        _event: &'a SessionStartEvent,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            let options = &self.options;
            if options.project_id.is_empty() || !(options.enabled)() {
                return;
            }
            let result = self
                .scheduler
                .start(
                    options.project_dir.clone(),
                    &*options.clock,
                    cancel,
                    |prev, now, signal| Batch::new(options.clone(), prev, now, signal).run(),
                )
                .await;
            if let Err(error) = result {
                options
                    .warnings
                    .lock()
                    .unwrap()
                    .push(format!("skill distillation: {error}"));
            }
        })
    }
}

#[derive(Default)]
struct Scheduler(tokio::sync::Mutex<Schedule>);

#[derive(Default)]
struct Schedule {
    task: Option<(CancelSource, JoinHandle<()>)>,
    closed: bool,
}
impl Schedule {
    fn running(&self) -> bool {
        self.task
            .as_ref()
            .is_some_and(|(_, task)| !task.is_finished())
    }
}

impl Scheduler {
    async fn start<F: Future<Output = ()> + Send + 'static>(
        &self,
        dir: PathBuf,
        clock: &(dyn Fn() -> i64 + Sync),
        parent: Option<&CancelSignal>,
        run: impl FnOnce(i64, i64, CancelSignal) -> F,
    ) -> io::Result<()> {
        // A start that sees a running batch belongs to the next cycle, even if
        // that batch finishes while the new count is being saved.
        let mut schedule = self.0.lock().await;
        if schedule.closed || parent.is_some_and(CancelSignal::is_cancelled) {
            return Ok(());
        }
        let running = schedule.running();
        let now = clock();
        let selected = spawn_blocking(move || -> io::Result<Option<i64>> {
            let mut state = SkillDistillState::load(&dir)?;
            state.sessions_since_distill = state.sessions_since_distill.saturating_add(1);
            let prev = state.last_distill_at;
            let due = state.sessions_since_distill >= 8
                || (prev != 0 && now.saturating_sub(prev) >= 7 * 86400);
            let launch = due && !running;
            if launch {
                state.last_distill_at = now;
                state.sessions_since_distill = 0;
            }
            state.save(&dir)?;
            Ok(launch.then_some(prev))
        })
        .await??;
        if let Some(prev) = selected {
            let (source, signal) = parent.map_or_else(CancelSource::new, CancelSignal::child);
            schedule.task = Some((source, tokio::spawn(run(prev, now, signal))));
        }
        Ok(())
    }
    async fn shutdown(&self) {
        let task = {
            let mut schedule = self.0.lock().await;
            schedule.closed = true;
            schedule.task.take()
        };
        if let Some((source, handle)) = task {
            source.cancel();
            let _ = handle.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn reset_is_visible_to_batch_and_starts_while_running_count_towards_next_batch() {
        let dir = std::env::temp_dir().join(format!(
            "arbitrate-cadence-{}",
            arbitrate_state::session::generate_id().unwrap()
        ));
        SkillDistillState {
            sessions_since_distill: 7,
            ..Default::default()
        }
        .save(&dir)
        .unwrap();
        let scheduler = Scheduler::default();
        let runs = Arc::new(AtomicUsize::new(0));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let start = || {
            let path = dir.clone();
            let runs = runs.clone();
            let tx = tx.clone();
            scheduler.start(
                dir.clone(),
                &|| 700,
                None,
                move |prev, now, cancel| async move {
                    runs.fetch_add(1, Ordering::Relaxed);
                    let state = SkillDistillState::load(&path).unwrap();
                    tx.send((prev, now, state.last_distill_at)).unwrap();
                    cancel.cancelled().await;
                },
            )
        };
        let (a, b, c, d) = tokio::join!(start(), start(), start(), start());
        for r in [a, b, c, d] {
            r.unwrap();
        }
        let saved = SkillDistillState::load(&dir).unwrap();
        assert_eq!(saved.sessions_since_distill, 3);
        assert_eq!(saved.last_distill_at, 700);
        assert_eq!(rx.recv().await, Some((0, 700, 700)));
        scheduler.shutdown().await;
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert_eq!(SkillDistillState::load(&dir).unwrap(), saved);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
