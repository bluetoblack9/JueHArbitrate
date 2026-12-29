//! Unix process-group tree primitive with irreversible `UnixTreePhase` state machine.
//!
//! POSIX OS boundary: unprivileged process groups (`setpgid(0, 0)`) guarantee cleanup
//! and read-only verification (`killpg(pgid, 0) == ESRCH`) for all descendants remaining
//! in the job's process group, but cannot track descendants that voluntarily detach into
//! a new session/process group via `setsid()`/`setpgid()`.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tokio::io::unix::AsyncFd;
use tokio::sync::{oneshot, watch};

use super::{BgJobError, DESCENDANT_EXIT_TIMEOUT, Job, SpawnError, SpawnSpec};

/// Non-blocking async pipe reader backed by `AsyncFd<OwnedFd>`.
#[derive(Debug)]
pub struct PipeReader {
    fd: OwnedFd,
}

impl PipeReader {
    pub(super) async fn pump_to_job(self, job: Arc<Job>, mut stop_rx: watch::Receiver<bool>) {
        let _ = tokio::select! {
            result = self.consume(|bytes| job.append_output_internal(bytes)) => result,
            _ = async {
                while !*stop_rx.borrow_and_update() && stop_rx.changed().await.is_ok() {}
            } => Ok(()),
        };
    }

    pub(crate) async fn consume(self, mut capture: impl FnMut(&[u8])) -> io::Result<()> {
        set_nonblock(self.fd.as_raw_fd())?;
        // SAFETY: the exclusively owned FD remains valid while registered.
        let async_fd = unsafe { AsyncFd::register(self.fd) }?;
        let mut buf = [0u8; 8192];
        loop {
            let mut readiness = async_fd.readable().await?;
            match readiness.try_io(|fd| {
                let n = unsafe {
                    libc::read(fd.get_ref().as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
                };
                if n >= 0 {
                    Ok(n as usize)
                } else {
                    Err(io::Error::last_os_error())
                }
            }) {
                Ok(Ok(0)) => return Ok(()),
                Ok(Ok(n)) => {
                    capture(&buf[..n]);
                    tokio::task::consume_budget().await;
                }
                Ok(Err(err)) if err.kind() == io::ErrorKind::Interrupted => {}
                Ok(Err(err)) => return Err(err),
                Err(_) => {}
            }
        }
    }
}

fn set_nonblock(fd: i32) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn make_cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let (reader, writer) = io::pipe()?;
    Ok((reader.into(), writer.into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnixTreePhase {
    Live {
        pid: i32,
        pgid: i32,
    },
    /// Irreversible no-signal phase entered BEFORE submitting `waitpid(pid)`.
    /// Even if awaiting `reap_join` is cancelled, retries and `Drop` will never
    /// send `SIGKILL` to `pgid` again.
    ReapingLeader {
        pid: i32,
        pgid: i32,
    },
    LeaderReapedObserving {
        pgid: i32,
    },
    Clean,
}

/// Platform-owned Unix process tree (never leaks raw PGID outside).
pub struct ProcessTree {
    phase: UnixTreePhase,
    stdout: Option<PipeReader>,
    stderr: Option<PipeReader>,
    waiter_rx: Option<oneshot::Receiver<io::Result<i32>>>,
    waiter_join: Option<tokio::task::JoinHandle<()>>,
    reap_join: Option<tokio::task::JoinHandle<Result<(), String>>>,
    descendant_timeout: Duration,
    #[cfg(test)]
    sigkill_count: Arc<AtomicUsize>,
    #[cfg(test)]
    reap_pause: Option<
        Box<(
            tokio::sync::oneshot::Sender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
}

impl std::fmt::Debug for ProcessTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessTree")
            .field("phase", &self.phase)
            .finish()
    }
}

impl ProcessTree {
    pub fn spawn(spec: &SpawnSpec) -> Result<Self, SpawnError> {
        Self::spawn_guarded(spec, || Ok(()))
    }

    pub(crate) fn spawn_guarded(
        spec: &SpawnSpec,
        authorize: impl FnOnce() -> Result<(), SpawnError>,
    ) -> Result<Self, SpawnError> {
        Self::spawn_with_overrides_guarded(spec, &[], authorize)
    }

    pub(super) fn spawn_with_overrides(
        spec: &SpawnSpec,
        env_overrides: &[(String, String)],
    ) -> Result<Self, SpawnError> {
        Self::spawn_with_overrides_guarded(spec, env_overrides, || Ok(()))
    }

    fn spawn_with_overrides_guarded(
        spec: &SpawnSpec,
        env_overrides: &[(String, String)],
        authorize: impl FnOnce() -> Result<(), SpawnError>,
    ) -> Result<Self, SpawnError> {
        let (out_r, out_w) = make_cloexec_pipe().map_err(|e| SpawnError {
            message: format!("create stdout pipe: {e}"),
            uncleaned: None,
        })?;
        let (err_r, err_w) = make_cloexec_pipe().map_err(|e| SpawnError {
            message: format!("create stderr pipe: {e}"),
            uncleaned: None,
        })?;

        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out_w))
            .stderr(Stdio::from(err_w));

        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        if let Some(env_vars) = &spec.env {
            cmd.env_clear();
            for (k, v) in env_vars {
                cmd.env(k, v);
            }
        }

        cmd.envs(env_overrides.iter().map(|(key, value)| (key, value)));

        // Put child into its own process group (`pgid == pid`) before exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }

        authorize()?;
        let child = cmd.spawn().map_err(|e| SpawnError {
            message: format!("spawn {:?}: {e}", spec.program),
            uncleaned: None,
        })?;
        let pid = child.id() as i32;
        // Best-effort parent-side setpgid to close the fork/exec race window.
        let _ = unsafe { libc::setpgid(pid, pid) };
        // We manage waitid(WNOWAIT) + waitpid directly; dropping `std::process::Child`
        // does not kill or reap the child on Unix.
        drop(child);

        Ok(Self {
            phase: UnixTreePhase::Live { pid, pgid: pid },
            stdout: Some(PipeReader { fd: out_r }),
            stderr: Some(PipeReader { fd: err_r }),
            waiter_rx: None,
            waiter_join: None,
            reap_join: None,
            descendant_timeout: DESCENDANT_EXIT_TIMEOUT,
            #[cfg(test)]
            sigkill_count: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            reap_pause: None,
        })
    }

    pub fn take_stdout(&mut self) -> Option<PipeReader> {
        self.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<PipeReader> {
        self.stderr.take()
    }

    /// Give a cooperating child a chance to shut down its own process groups.
    /// The caller still owns the mandatory group cleanup and reap.
    pub(crate) fn request_leader_shutdown(&self) -> io::Result<()> {
        if let UnixTreePhase::Live { pid, .. } = self.phase {
            // SAFETY: the unreaped direct child pins this PID throughout Live.
            if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// Waits for the direct child process to exit using `waitid(P_PID, pid, WEXITED | WNOWAIT)`
    /// WITHOUT reaping it so `pgid == pid` stays kernel-pinned until `terminate_and_verify_reap`.
    pub async fn wait_leader_exit(&mut self) -> Result<i32, BgJobError> {
        let UnixTreePhase::Live { pid, .. } = self.phase else {
            return Ok(0);
        };
        if self.waiter_rx.is_none() {
            let (tx, rx) = oneshot::channel();
            let join = tokio::task::spawn_blocking(move || {
                let res = waitid_nowait(pid);
                let _ = tx.send(res);
            });
            self.waiter_rx = Some(rx);
            self.waiter_join = Some(join);
        }
        let rx = self.waiter_rx.as_mut().expect("waiter_rx initialized");
        let result = rx.await;
        // A cancelled waiter may be resumed during graceful shutdown. Never
        // poll a completed oneshot again, even if joining the helper yields.
        self.waiter_rx = None;
        match result {
            Ok(Ok(code)) => {
                if let Some(j) = self.waiter_join.take() {
                    let _ = j.await;
                }
                Ok(code)
            }
            Ok(Err(err)) => Err(BgJobError::KillFailed(format!("waitid(WNOWAIT): {err}"))),
            Err(_) => Err(BgJobError::KillFailed("waitid helper cancelled".into())),
        }
    }

    /// Exclusively terminates and verifies process-group cleanup with an irreversible
    /// no-signal transition BEFORE `waitpid(pid)` is submitted.
    ///
    /// Destructive `killpg(pgid, SIGKILL)` is ONLY ever sent while in `Live` phase
    /// (before `waitpid` is submitted). Once `ReapingLeader` or `LeaderReapedObserving`
    /// is entered, retries and `Drop` NEVER send `SIGKILL` to `pgid`: retries first
    /// await the preserved `reap_join` handle until leader reap completes, then perform
    /// ONLY read-only `killpg(pgid, 0) == ESRCH` polling.
    pub async fn terminate_and_verify_reap(&mut self) -> Result<(), String> {
        match self.phase {
            UnixTreePhase::Clean => return Ok(()),
            UnixTreePhase::Live { pid, pgid } => {
                self.send_sigkill_pgid(pid, pgid)?;

                // Ensure leader has entered zombie state (waitid WNOWAIT) before second killpg.
                // Preserve waiter_join across cancellation so we don't leak extra blocking tasks.
                if self.waiter_join.is_none() {
                    let (tx, rx) = oneshot::channel();
                    let join = tokio::task::spawn_blocking(move || {
                        let res = waitid_nowait(pid);
                        let _ = tx.send(res);
                    });
                    self.waiter_rx = Some(rx);
                    self.waiter_join = Some(join);
                }
                if let Some(join) = self.waiter_join.as_mut() {
                    let _ = join.await;
                }
                self.waiter_join = None;
                self.waiter_rx = None;

                // Second killpg while leader is still unreaped zombie closes fork race window.
                self.send_sigkill_pgid(pid, pgid)?;

                // Enter irreversible no-signal phase BEFORE submitting waitpid(pid) so
                // cancellation while awaiting `reap_join` can never cause a retry or Drop
                // to SIGKILL a potentially reused PGID.
                self.phase = UnixTreePhase::ReapingLeader { pid, pgid };
                #[cfg(test)]
                let pause = self.reap_pause.take();
                self.reap_join = Some(tokio::task::spawn_blocking(move || {
                    #[cfg(test)]
                    if let Some(pause) = pause {
                        let (entered_tx, release_rx) = *pause;
                        let _ = entered_tx.send(());
                        let _ = release_rx.recv();
                    }
                    reap_pid(pid)
                }));
            }
            UnixTreePhase::ReapingLeader { .. } | UnixTreePhase::LeaderReapedObserving { .. } => {}
        }

        if let UnixTreePhase::ReapingLeader { pid, pgid } = self.phase {
            if self.reap_join.is_none() {
                self.reap_join = Some(tokio::task::spawn_blocking(move || reap_pid(pid)));
            }
            // Await via `&mut` without taking first so cancellation preserves `reap_join`.
            let join_res = self
                .reap_join
                .as_mut()
                .expect("reap_join initialized")
                .await;
            self.reap_join = None;
            join_res.map_err(|e| format!("reap join failed: {e}"))??;
            self.phase = UnixTreePhase::LeaderReapedObserving { pgid };
        }

        if let UnixTreePhase::LeaderReapedObserving { pgid } = self.phase {
            let deadline = Instant::now() + self.descendant_timeout;
            loop {
                let rc = unsafe { libc::killpg(pgid, 0) };
                if rc == -1 {
                    let err = io::Error::last_os_error();
                    let raw = err.raw_os_error();
                    if raw == Some(libc::ESRCH) {
                        self.phase = UnixTreePhase::Clean;
                        return Ok(());
                    }
                    // macOS/XNU returns EPERM while a reparented zombie grandchild is
                    // still waiting for launchd to reap it; keep polling until ESRCH
                    // or deadline (still fails closed on timeout).
                    #[cfg(target_os = "macos")]
                    let transient_eperm = raw == Some(libc::EPERM);
                    #[cfg(not(target_os = "macos"))]
                    let transient_eperm = false;

                    if !transient_eperm {
                        return Err(format!("killpg({pgid}, 0) probe failed: {err}"));
                    }
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "process group {pgid} still has live members after {:?}",
                        self.descendant_timeout
                    ));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        Ok(())
    }

    fn send_sigkill_pgid(&self, pid: i32, pgid: i32) -> Result<(), String> {
        #[cfg(test)]
        self.sigkill_count.fetch_add(1, Ordering::SeqCst);

        let rc = unsafe { libc::killpg(pgid, libc::SIGKILL) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        // macOS/XNU quirk: `killpg(pgid, SIGKILL)` returns `EPERM` when the sole
        // remaining member of `pgid` is an already-exited zombie (held unreaped
        // via `waitid(WNOWAIT)`). Allow proceeding to reap `pid` ONLY if `pid` is
        // verified zombie; post-reap `killpg(pgid, 0) == ESRCH` still verifies no
        // live descendants remain.
        #[cfg(target_os = "macos")]
        if err.raw_os_error() == Some(libc::EPERM) && is_pid_zombie(pid) {
            return Ok(());
        }
        let _ = pid;
        Err(format!("killpg({pgid}, SIGKILL) failed: {err}"))
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        if let UnixTreePhase::Live { pid, pgid } = self.phase {
            #[cfg(test)]
            self.sigkill_count.fetch_add(1, Ordering::SeqCst);
            let _ = unsafe { libc::killpg(pgid, libc::SIGKILL) };
            let mut status: libc::c_int = 0;
            let _ = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        }
    }
}

#[cfg(target_os = "macos")]
fn is_pid_zombie(pid: i32) -> bool {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
        )
    };
    rc == 0 && unsafe { info.si_pid() } == pid
}

fn waitid_nowait(pid: i32) -> io::Result<i32> {
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            let code = unsafe { info.si_status() };
            return Ok(code);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

fn reap_pid(pid: i32) -> Result<(), String> {
    loop {
        let mut status: libc::c_int = 0;
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc == pid {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if err.raw_os_error() == Some(libc::ECHILD) {
            return Ok(());
        }
        return Err(format!("waitpid({pid}) failed: {err}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn leader_reaped_observing_retry_sends_zero_second_sigkill() {
        // Keep the process group alive until the first observation completes,
        // even if this test is descheduled before the observation starts.
        let fixture =
            std::env::temp_dir().join(format!("arbitrate-observation-{}", std::process::id()));
        std::fs::create_dir(&fixture).unwrap();
        let spec = SpawnSpec {
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "while [ ! -f release ]; do /bin/sleep 0.01; done".into(),
            ],
            cwd: Some(fixture.clone()),
            env: None,
        };
        let mut tree = ProcessTree::spawn(&spec).unwrap();
        let pgid = match tree.phase {
            UnixTreePhase::Live { pgid, .. } => pgid,
            _ => panic!("expected Live"),
        };
        // Simulate: leader was already reaped and we entered LeaderReapedObserving
        // with a very short observation timeout (20ms) while pgid is still alive.
        tree.phase = UnixTreePhase::LeaderReapedObserving { pgid };
        tree.descendant_timeout = Duration::from_millis(20);
        let sigkill_counter = Arc::clone(&tree.sigkill_count);

        let first = tree.terminate_and_verify_reap().await;
        std::fs::write(fixture.join("release"), []).unwrap();
        tokio::task::spawn_blocking(move || reap_pid(pgid))
            .await
            .unwrap()
            .unwrap();
        std::fs::remove_dir_all(fixture).unwrap();
        assert!(first.is_err(), "pgid should still be alive after 20ms");
        assert_eq!(sigkill_counter.load(Ordering::SeqCst), 0);
        assert_eq!(tree.phase, UnixTreePhase::LeaderReapedObserving { pgid });

        // After the group exits, read-only observation reaches Clean without
        // issuing SIGKILL.
        tree.descendant_timeout = Duration::from_secs(2);
        let second = tree.terminate_and_verify_reap().await;
        assert!(
            second.is_ok(),
            "retry should observe ESRCH -> Clean: {second:?}"
        );
        assert_eq!(tree.phase, UnixTreePhase::Clean);
        assert_eq!(
            sigkill_counter.load(Ordering::SeqCst),
            0,
            "LeaderReapedObserving must NEVER send SIGKILL on retry"
        );
    }

    #[tokio::test]
    async fn cancel_during_reaping_leader_never_resends_sigkill_on_retry_or_drop() {
        // Case 1: Cancel `terminate_and_verify_reap()` while `waitpid` blocking task is
        // in flight -> phase is already ReapingLeader and reap_join is preserved ->
        // background reap finishes -> retry transitions to Clean with ZERO new SIGKILLs.
        let spec = SpawnSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "sleep 30".into()],
            cwd: None,
            env: None,
        };
        let mut tree = ProcessTree::spawn(&spec).unwrap();
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        tree.reap_pause = Some(Box::new((entered_tx, release_rx)));
        let kills = Arc::clone(&tree.sigkill_count);

        let mut entered_rx = entered_rx;
        tokio::select! {
            _ = tree.terminate_and_verify_reap() => panic!("expected cancellation while reap is gated"),
            _ = &mut entered_rx => {}
        }

        assert!(
            matches!(tree.phase, UnixTreePhase::ReapingLeader { .. }),
            "must enter ReapingLeader before waitpid runs: {:?}",
            tree.phase
        );
        assert!(
            tree.reap_join.is_some(),
            "cancellation must preserve in-flight reap_join"
        );
        assert_eq!(kills.load(Ordering::SeqCst), 2);

        // Allow background waitpid to finish reaping while nobody is awaiting it.
        release_tx.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Retry awaits the preserved reap_join and reaches Clean with ZERO new SIGKILLs!
        tree.terminate_and_verify_reap()
            .await
            .expect("retry after cancelled reap must reach Clean");
        assert_eq!(tree.phase, UnixTreePhase::Clean);
        assert_eq!(
            kills.load(Ordering::SeqCst),
            2,
            "retry from ReapingLeader must NEVER send SIGKILL again"
        );

        // Case 2: Cancel in ReapingLeader and immediately Drop ProcessTree ->
        // Drop must NEVER send SIGKILL to the potentially reused PGID.
        let mut tree2 = ProcessTree::spawn(&spec).unwrap();
        let (entered_tx2, mut entered_rx2) = oneshot::channel();
        let (release_tx2, release_rx2) = std::sync::mpsc::channel();
        tree2.reap_pause = Some(Box::new((entered_tx2, release_rx2)));
        let kills2 = Arc::clone(&tree2.sigkill_count);

        tokio::select! {
            _ = tree2.terminate_and_verify_reap() => panic!("expected cancellation while reap is gated"),
            _ = &mut entered_rx2 => {}
        }
        assert!(matches!(tree2.phase, UnixTreePhase::ReapingLeader { .. }));
        assert_eq!(kills2.load(Ordering::SeqCst), 2);

        drop(tree2);
        assert_eq!(
            kills2.load(Ordering::SeqCst),
            2,
            "Drop in ReapingLeader must NEVER send SIGKILL"
        );
        // Release background blocking thread so the test process exits cleanly without leaking zombies.
        let _ = release_tx2.send(());
    }
}
