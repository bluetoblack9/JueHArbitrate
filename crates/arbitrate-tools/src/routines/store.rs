//! Persistent `jobs.jsonl` store with strict v1 validation, locking, and atomic rewrite.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use arbitrate_state::atomic::write_atomic_0600;

use super::RoutineError;
use super::flock::FileLock;
use super::job::{Job, Status, validate_name};

/// Controls duplicate-name behavior in [`Store::create`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CreateOptions {
    pub force: bool,
}

/// Outcome of [`Store::mark_run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkRunOutcome {
    Updated(Box<Job>),
    Deleted,
}

pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Concurrent-safe persistent cron job store backed by `jobs.jsonl`.
pub struct Store {
    path: PathBuf,
    mu: RwLock<()>,
    clock: ClockFn,
}

impl Store {
    pub fn new(path: PathBuf) -> Self {
        Self::with_clock(path, Arc::new(arbitrate_state::atomic::unix_now_secs))
    }

    pub fn with_clock(path: PathBuf, clock: ClockFn) -> Self {
        Self {
            path,
            mu: RwLock::new(()),
            clock,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock_path(&self) -> PathBuf {
        let mut os = self.path.as_os_str().to_os_string();
        os.push(".lock");
        PathBuf::from(os)
    }

    pub fn list(&self) -> Result<Vec<Job>, RoutineError> {
        let _guard = self.mu.read().unwrap_or_else(|e| e.into_inner());
        if !self.path.try_exists()? {
            return Ok(Vec::new());
        }
        let _flock = FileLock::lock_shared_if_exists(&self.lock_path())?;
        self.load_unlocked()
    }

    pub fn get(&self, name: &str) -> Result<Job, RoutineError> {
        validate_name(name)?;
        let jobs = self.list()?;
        jobs.into_iter()
            .find(|job| job.name == name)
            .ok_or_else(|| RoutineError::JobNotFound(name.to_owned()))
    }

    pub fn create(&self, mut job: Job, opts: CreateOptions) -> Result<Job, RoutineError> {
        validate_name(&job.name)?;
        if job.schedule.is_zero() {
            return Err(RoutineError::InvalidJob(format!(
                "routines: job {:?} missing schedule",
                job.name
            )));
        }
        if job.prompt.is_empty() {
            return Err(RoutineError::InvalidJob(format!(
                "routines: job {:?} missing prompt",
                job.name
            )));
        }

        let _guard = self.mu.write().unwrap_or_else(|e| e.into_inner());
        let _flock = FileLock::lock_blocking(&self.lock_path())?;
        let mut jobs = self.load_unlocked()?;
        let now = (self.clock)();

        if job.next_run_at.is_none() {
            let next = job.schedule.next(now).ok_or_else(|| {
                RoutineError::InvalidSchedule(format!(
                    "routines: schedule {:?} has no upcoming fire time",
                    job.schedule.raw()
                ))
            })?;
            job.next_run_at = Some(next);
        }

        if let Some(pos) = jobs.iter().position(|existing| existing.name == job.name) {
            if !opts.force {
                return Err(RoutineError::JobExists(job.name));
            }
            let prev = &jobs[pos];
            job.created_at = prev.created_at;
            job.run_count = prev.run_count;
            job.last_run_at = prev.last_run_at;
            job.last_run_id = prev.last_run_id.clone();
            job.last_status = prev.last_status;
            job.last_error = prev.last_error.clone();
            jobs[pos] = job.clone();
        } else {
            if job.created_at == 0 {
                job.created_at = now;
            }
            jobs.push(job.clone());
        }

        self.save_unlocked(&mut jobs)?;
        Ok(job)
    }

    pub fn delete(&self, name: &str) -> Result<(), RoutineError> {
        validate_name(name)?;
        let _guard = self.mu.write().unwrap_or_else(|e| e.into_inner());
        let _flock = FileLock::lock_blocking(&self.lock_path())?;
        let mut jobs = self.load_unlocked()?;
        let Some(pos) = jobs.iter().position(|existing| existing.name == name) else {
            return Err(RoutineError::JobNotFound(name.to_owned()));
        };
        jobs.remove(pos);
        self.save_unlocked(&mut jobs)?;
        Ok(())
    }

    pub fn mark_run(
        &self,
        name: &str,
        run_id: &str,
        status: Status,
        err_msg: &str,
        ran_at: i64,
    ) -> Result<MarkRunOutcome, RoutineError> {
        validate_name(name)?;
        let _guard = self.mu.write().unwrap_or_else(|e| e.into_inner());
        let _flock = FileLock::lock_blocking(&self.lock_path())?;
        let mut jobs = self.load_unlocked()?;
        let Some(pos) = jobs.iter().position(|existing| existing.name == name) else {
            return Err(RoutineError::JobNotFound(name.to_owned()));
        };

        let outcome = {
            let job = &mut jobs[pos];
            job.run_count = job.run_count.saturating_add(1);
            job.last_run_at = Some(ran_at);
            job.last_run_id = run_id.to_owned();
            job.last_status = status;
            job.last_error = err_msg.to_owned();
            if job.max_runs > 0 && job.run_count >= job.max_runs {
                jobs.remove(pos);
                MarkRunOutcome::Deleted
            } else {
                job.next_run_at = job.schedule.next(ran_at);
                MarkRunOutcome::Updated(Box::new(job.clone()))
            }
        };

        self.save_unlocked(&mut jobs)?;
        Ok(outcome)
    }

    fn load_unlocked(&self) -> Result<Vec<Job>, RoutineError> {
        let raw = match std::fs::read_to_string(&self.path) {
            Ok(data) => data,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(RoutineError::Io(err)),
        };

        let mut jobs = Vec::new();
        let mut seen = HashSet::new();
        for (idx, line) in raw.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let line_no = idx + 1;
            let job =
                Job::from_v1_json_line(trimmed).map_err(|err| RoutineError::CorruptStore {
                    line: line_no,
                    reason: err.to_string(),
                })?;
            if !seen.insert(job.name.clone()) {
                return Err(RoutineError::CorruptStore {
                    line: line_no,
                    reason: format!("duplicate job name {:?}", job.name),
                });
            }
            jobs.push(job);
        }

        jobs.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(jobs)
    }

    fn save_unlocked(&self, jobs: &mut [Job]) -> Result<(), RoutineError> {
        jobs.sort_by(|a, b| a.name.cmp(&b.name));
        let mut buf = String::new();
        for job in jobs.iter() {
            let line = job.to_v1_json_line()?;
            buf.push_str(&line);
            buf.push('\n');
        }
        write_atomic_0600(&self.path, buf.as_bytes())?;
        Ok(())
    }
}
