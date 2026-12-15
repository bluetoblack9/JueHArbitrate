use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use arbitrate_tools::bgjob::{
    BgJobError, DEFAULT_FOREGROUND_HEAD_CAP, DEFAULT_RING_CAP, Manager, ProcessTree, SpawnSpec,
    Status, WaitReason,
};
use arbitrate_tools::cancel::CancelSource;

#[cfg(unix)]
fn shell_spec(script: &str) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), script.into()],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn shell_spec(script: &str) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("cmd.exe"),
        args: vec!["/C".into(), script.into()],
        cwd: None,
        env: None,
    }
}

#[test]
fn manual_launch_poll_ring_overflow_and_concurrency_cap() {
    let m = Manager::with_config(8, 2);
    let j1 = m.launch("echo hi").unwrap();
    assert_eq!(j1.id(), "bg-1");
    assert_eq!(j1.command(), "echo hi");
    assert_eq!(j1.status(), Status::Running);

    j1.write_output(b"hello ");
    let p1 = m.poll(j1.id()).unwrap();
    assert_eq!(p1.window, b"hello ");
    assert_eq!(p1.dropped, 0);
    assert_eq!(p1.status, Status::Running);

    // Second poll returns empty window
    let p2 = m.poll(j1.id()).unwrap();
    assert!(p2.window.is_empty());

    // Overflow 8-byte ring
    j1.write_output(b"0123456789ABCDEF");
    let p3 = m.poll(j1.id()).unwrap();
    assert_eq!(p3.window, b"89ABCDEF");
    assert_eq!(p3.dropped, 8);

    // Concurrency cap 2
    let _j2 = m.launch("second").unwrap();
    assert!(matches!(
        m.launch("third"),
        Err(BgJobError::TooManyJobs { running: 2, max: 2 })
    ));

    // Finishing one frees a slot
    j1.finish(0);
    let p4 = m.poll(j1.id()).unwrap();
    assert_eq!(p4.status, Status::Exited);
    assert_eq!(p4.exit_code, 0);
    assert!(m.launch("fourth").is_ok());
}

#[tokio::test]
async fn manual_wait_exit_regex_timeout_cancel_and_bad_regex() {
    let m = Arc::new(Manager::new());

    // Unknown job errors
    assert!(matches!(
        m.poll("bg-99"),
        Err(BgJobError::UnknownJob { .. })
    ));
    assert!(matches!(
        m.wait("bg-99", None, Some(Duration::from_secs(1)), None)
            .await,
        Err(BgJobError::UnknownJob { .. })
    ));
    assert!(matches!(
        m.kill("bg-99").await,
        Err(BgJobError::UnknownJob { .. })
    ));

    // Bad regex errors without blocking
    let j_bad = m.launch("bad-re").unwrap();
    assert!(matches!(
        m.wait(j_bad.id(), Some("("), Some(Duration::from_secs(1)), None)
            .await,
        Err(BgJobError::InvalidRegex { .. })
    ));

    // Exit wait
    let j_exit = m.launch("exit").unwrap();
    let j_exit_c = Arc::clone(&j_exit);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        j_exit_c.write_output(b"done\n");
        j_exit_c.finish(3);
    });
    let wr = m
        .wait(j_exit.id(), None, Some(Duration::from_secs(2)), None)
        .await
        .unwrap();
    assert_eq!(wr.reason, WaitReason::Exited);
    assert_eq!(wr.status, Status::Exited);
    assert_eq!(wr.exit_code, 3);
    assert!(String::from_utf8_lossy(&wr.window).contains("done"));

    // Until regex matches without killing job
    let j_re = m.launch("server").unwrap();
    let j_re_c = Arc::clone(&j_re);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        j_re_c.write_output(b"booting...\nListening on :8080\n");
    });
    let wr_re = m
        .wait(
            j_re.id(),
            Some(r"Listening on :\d+"),
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(wr_re.reason, WaitReason::Matched);
    assert_eq!(wr_re.status, Status::Running);

    // Timeout leaves job running
    let j_to = m.launch("hang").unwrap();
    let wr_to = m
        .wait(j_to.id(), None, Some(Duration::from_millis(40)), None)
        .await
        .unwrap();
    assert_eq!(wr_to.reason, WaitReason::Timeout);
    assert_eq!(wr_to.status, Status::Running);

    // Cancel wait returns Err(Cancelled(WaitResult)) and leaves job running
    let (src, sig) = CancelSource::new();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        src.cancel();
    });
    let err_c = m
        .wait(j_to.id(), None, Some(Duration::from_secs(5)), Some(sig))
        .await
        .unwrap_err();
    match err_c {
        BgJobError::Cancelled(wr_c) => {
            assert_eq!(wr_c.reason, WaitReason::Cancelled);
            assert_eq!(wr_c.status, Status::Running);
        }
        other => panic!("expected Cancelled, got {other:?}"),
    }
    assert_eq!(m.poll(j_to.id()).unwrap().status, Status::Running);
}

#[tokio::test]
async fn cleanup_failed_still_occupies_slot_until_retry_succeeds() {
    let m = Manager::with_config(DEFAULT_RING_CAP, 1);
    let j = m.launch("stubborn").unwrap();
    let should_fail = Arc::new(AtomicBool::new(true));
    let attempts = Arc::new(AtomicUsize::new(0));
    let sf = Arc::clone(&should_fail);
    let att = Arc::clone(&attempts);
    j.set_killer(Arc::new(move || {
        att.fetch_add(1, Ordering::SeqCst);
        if sf.load(Ordering::SeqCst) {
            Err("still alive".into())
        } else {
            Ok(())
        }
    }));

    // First kill fails -> CleanupFailed
    assert!(matches!(
        m.kill(j.id()).await,
        Err(BgJobError::KillFailed(_))
    ));
    assert_eq!(j.status(), Status::CleanupFailed);
    assert!(j.status().occupies_slot());
    assert!(j.cleanup_error().is_some());

    // CleanupFailed MUST still occupy concurrency slot
    assert!(matches!(
        m.launch("blocked"),
        Err(BgJobError::TooManyJobs { running: 1, max: 1 })
    ));

    // Retry succeeds -> transitions to Killed and frees slot
    should_fail.store(false, Ordering::SeqCst);
    m.kill(j.id()).await.unwrap();
    assert_eq!(j.status(), Status::Killed);
    assert!(!j.status().occupies_slot());
    assert!(j.status().is_terminal_clean());
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(m.launch("now-allowed").is_ok());
}

#[tokio::test]
async fn foreground_head_tail_preservation_65k_overlap_and_128k_burst() {
    let m = Manager::new();

    // 1. 65 KiB output: 8 KiB head + 64 KiB tail overlap -> capture_gap_bytes() == 0
    #[cfg(unix)]
    let spec_65k = shell_spec(
        r#"awk 'BEGIN { printf "HEAD65K:"; for(i=0;i<66544;i++) printf "A"; printf ":TAIL65K" }'"#,
    );
    #[cfg(windows)]
    let spec_65k = SpawnSpec {
        program: PathBuf::from("powershell.exe"),
        args: vec![
            "-NoProfile".into(),
            "-Command".into(),
            "$s='HEAD65K:'+('A'*66544)+':TAIL65K'; [Console]::Out.Write($s)".into(),
        ],
        cwd: None,
        env: None,
    };

    let fg1 = m.spawn_foreground("burst-65k", &spec_65k).unwrap();
    let wr1 = fg1.wait(Some(Duration::from_secs(10)), None).await.unwrap();
    assert_eq!(
        wr1.status,
        Status::Exited,
        "wr1 cleanup_error={:?}",
        wr1.cleanup_error
    );
    let snap1 = fg1.head_tail_snapshot();
    assert_eq!(
        snap1.head.len(),
        DEFAULT_FOREGROUND_HEAD_CAP,
        "burst-65k: {wr1:?}"
    );
    assert!(snap1.head.starts_with(b"HEAD65K:"));
    assert!(snap1.tail.ends_with(b":TAIL65K"));
    assert_eq!(
        snap1.capture_gap_bytes(),
        0,
        "65 KiB output is completely covered by 8 KiB head + 64 KiB tail"
    );

    // 2. > 128 KiB burst BEFORE any poll()/wait() still preserves first 8 KiB head + last 64 KiB tail
    #[cfg(unix)]
    let spec_128k = shell_spec(
        r#"awk 'BEGIN { printf "HEAD128:"; for(i=0;i<140000;i++) printf "B"; printf ":TAIL128" }'"#,
    );
    #[cfg(windows)]
    let spec_128k = SpawnSpec {
        program: PathBuf::from("powershell.exe"),
        args: vec![
            "-NoProfile".into(),
            "-Command".into(),
            "$s='HEAD128:'+('B'*140000)+':TAIL128'; [Console]::Out.Write($s)".into(),
        ],
        cwd: None,
        env: None,
    };

    let fg2 = m.spawn_foreground("burst-128k", &spec_128k).unwrap();
    // Wait without polling first so ring overflows well before first read
    let wr2 = fg2.wait(Some(Duration::from_secs(10)), None).await.unwrap();
    assert_eq!(wr2.status, Status::Exited);
    let snap2 = fg2.head_tail_snapshot();
    assert_eq!(snap2.head.len(), DEFAULT_FOREGROUND_HEAD_CAP);
    assert!(snap2.head.starts_with(b"HEAD128:"));
    assert_eq!(snap2.tail.len(), DEFAULT_RING_CAP);
    assert!(snap2.tail.ends_with(b":TAIL128"));
    let expected_total = (8 + 140000 + 8) as u64;
    assert_eq!(snap2.total_bytes, expected_total);
    assert_eq!(
        snap2.capture_gap_bytes(),
        expected_total - (DEFAULT_FOREGROUND_HEAD_CAP + DEFAULT_RING_CAP) as u64
    );
}

#[tokio::test]
async fn foreground_spawn_success_immediately_followed_by_shutdown_is_tracked_and_killed() {
    let m = Arc::new(Manager::new());
    #[cfg(unix)]
    let sleep_cmd = "sleep 30";
    #[cfg(windows)]
    let sleep_cmd = "ping -n 30 127.0.0.1 >nul";

    let fg = m
        .spawn_foreground("fg-sleep", &shell_spec(sleep_cmd))
        .unwrap();
    let errs = m.shutdown().await;
    assert!(errs.is_empty(), "shutdown errors: {errs:?}");

    let wr = fg.wait(Some(Duration::from_secs(5)), None).await.unwrap();
    assert_eq!(wr.status, Status::Killed);

    // Subsequent foreground or background launch after shutdown returns ShuttingDown
    assert!(matches!(
        m.spawn_foreground("after", &shell_spec("echo no")),
        Err(BgJobError::ShuttingDown)
    ));
    assert!(matches!(
        m.launch_process("after-bg", &shell_spec("echo no")),
        Err(BgJobError::ShuttingDown)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn unix_early_exit_leader_with_closed_stdio_and_open_stdio_grandchildren_are_reaped() {
    let m = Manager::new();
    let pid_file_closed = std::env::temp_dir().join(format!(
        "arbitrate-bgjob-gc-closed-{}.pid",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&pid_file_closed);

    // Branch A (early EOF): grandchild closes all stdio fds; direct child exits immediately
    let script_closed = format!(
        "(sleep 30 </dev/null >/dev/null 2>&1 & echo $! > {}; exit 0)",
        pid_file_closed.display()
    );
    let j1 = m
        .launch_process("gc-closed", &shell_spec(&script_closed))
        .unwrap();
    let wr1 = m
        .wait(j1.id(), None, Some(Duration::from_secs(5)), None)
        .await
        .unwrap();
    assert_eq!(
        wr1.status,
        Status::Exited,
        "wr1 cleanup_error={:?}",
        wr1.cleanup_error
    );
    let gc_pid_1: i32 = std::fs::read_to_string(&pid_file_closed)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let _ = std::fs::remove_file(&pid_file_closed);
    // Independent check: grandchild must actually be dead (ESRCH)
    let rc1 = unsafe { libc::kill(gc_pid_1, 0) };
    assert_eq!(rc1, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH),
        "closed-stdio grandchild {gc_pid_1} leaked!"
    );

    // Branch B (250ms drain timeout): grandchild keeps stdout open; direct child exits immediately
    let pid_file_open = std::env::temp_dir().join(format!(
        "arbitrate-bgjob-gc-open-{}.pid",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&pid_file_open);
    let script_open = format!("(sleep 30 & echo $! > {}; exit 0)", pid_file_open.display());
    let j2 = m
        .launch_process("gc-open", &shell_spec(&script_open))
        .unwrap();
    let wr2 = m
        .wait(j2.id(), None, Some(Duration::from_secs(5)), None)
        .await
        .unwrap();
    assert_eq!(wr2.status, Status::Exited);
    let gc_pid_2: i32 = std::fs::read_to_string(&pid_file_open)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let _ = std::fs::remove_file(&pid_file_open);
    let rc2 = unsafe { libc::kill(gc_pid_2, 0) };
    assert_eq!(rc2, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH),
        "open-stdio grandchild {gc_pid_2} leaked!"
    );
}

#[tokio::test]
async fn four_concurrent_process_jobs_have_independent_pipe_eof() {
    let m = Arc::new(Manager::new());
    let mut ids = Vec::new();
    for i in 0..4usize {
        #[cfg(unix)]
        let cmd = format!("echo job-{i}-ok");
        #[cfg(windows)]
        let cmd = format!("echo job-{i}-ok");
        let j = m
            .launch_process(format!("j-{i}"), &shell_spec(&cmd))
            .unwrap();
        ids.push((i, j.id().to_string()));
    }
    let start = Instant::now();
    for (i, id) in ids {
        let wr = m
            .wait(&id, None, Some(Duration::from_secs(5)), None)
            .await
            .unwrap();
        assert_eq!(
            wr.status,
            Status::Exited,
            "cleanup_error={:?}",
            wr.cleanup_error
        );
        let text = String::from_utf8_lossy(&wr.window);
        assert!(text.contains(&format!("job-{i}-ok")), "job {i}: {wr:?}");
    }
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn adopt_uncleaned_transfers_process_tree_to_manager_cleanup_failed() {
    let m = Manager::new();
    #[cfg(unix)]
    let sleep_cmd = "sleep 30";
    #[cfg(windows)]
    let sleep_cmd = "ping -n 30 127.0.0.1 >nul";

    let tree = ProcessTree::spawn(&shell_spec(sleep_cmd)).unwrap();
    let adopted = m.adopt_uncleaned("adopted", tree, "simulated rollback timeout");
    assert_eq!(adopted.status(), Status::CleanupFailed);
    assert!(
        adopted
            .cleanup_error()
            .unwrap()
            .contains("rollback timeout")
    );

    // Manager::shutdown cleans up the adopted process tree cleanly
    let errs = m.shutdown().await;
    assert!(errs.is_empty(), "adopted cleanup failed: {errs:?}");
    assert_eq!(adopted.status(), Status::Killed);
}

#[tokio::test]
async fn kill_vs_finish_race_shutdown_running_only_and_concurrent_stress() {
    // Shutdown kills running jobs only, leaving exited jobs untouched.
    let m = Manager::new();
    let kills = Arc::new(AtomicUsize::new(0));
    let mk_killer = || {
        let k = Arc::clone(&kills);
        Arc::new(move || {
            k.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    };
    let r1 = m.launch("r1").unwrap();
    r1.set_killer(mk_killer());
    let r2 = m.launch("r2").unwrap();
    r2.set_killer(mk_killer());
    let done = m.launch("done").unwrap();
    done.set_killer(mk_killer());
    done.finish(0);

    let errs = m.shutdown().await;
    assert!(errs.is_empty());
    assert_eq!(kills.load(Ordering::SeqCst), 2);
    assert_eq!(m.poll(done.id()).unwrap().status, Status::Exited);

    // Kill racing Finish transitions cleanly to Exited or Killed.
    for _ in 0..50 {
        let m_race = Arc::new(Manager::new());
        let j = m_race.launch("race").unwrap();
        j.set_killer(Arc::new(|| Ok(())));
        let id = j.id().to_string();
        let j_f = Arc::clone(&j);
        let m_k = Arc::clone(&m_race);
        let t1 = tokio::spawn(async move { j_f.finish(0) });
        let t2 = tokio::spawn(async move {
            let _ = m_k.kill(&id).await;
        });
        t1.await.unwrap();
        t2.await.unwrap();
        assert!(j.status().is_terminal_clean());
    }

    // Concurrent writers, pollers, and shutdown
    let m_conc = Arc::new(Manager::with_config(256, 32));
    let mut ids = Vec::new();
    for i in 0..12 {
        let j = m_conc.launch(format!("job-{i}")).unwrap();
        j.set_killer(Arc::new(|| Ok(())));
        ids.push(j.id().to_string());
    }
    let mut tasks = Vec::new();
    for id in &ids {
        let j = m_conc.get(id).unwrap();
        tasks.push(tokio::spawn(async move {
            for _ in 0..50 {
                j.write_output(b"0123456789");
            }
        }));
        let m_p = Arc::clone(&m_conc);
        let id_p = id.clone();
        tasks.push(tokio::spawn(async move {
            for _ in 0..50 {
                let _ = m_p.poll(&id_p);
            }
        }));
    }
    let m_s = Arc::clone(&m_conc);
    tasks.push(tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let _ = m_s.shutdown().await;
    }));
    for t in tasks {
        t.await.unwrap();
    }
}

#[tokio::test]
async fn manual_apis_are_noop_on_managed_process_jobs() {
    let m = Manager::with_config(DEFAULT_RING_CAP, 1);
    #[cfg(unix)]
    let sleep_cmd = "sleep 30";
    #[cfg(windows)]
    let sleep_cmd = "ping -n 30 127.0.0.1 >nul";

    let job = m
        .launch_process("managed-sleep", &shell_spec(sleep_cmd))
        .unwrap();

    // Calling manual-job APIs on a process-managed job must be a complete no-op.
    let fake_killer_calls = Arc::new(AtomicUsize::new(0));
    let fk = Arc::clone(&fake_killer_calls);
    job.set_killer(Arc::new(move || {
        fk.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }));
    job.write_output(b"forged-output");
    job.finish(0);

    // Status remains Running, output does not contain forged bytes, and concurrency slot stays held.
    assert_eq!(job.status(), Status::Running);
    let polled = m.poll(job.id()).unwrap();
    assert_eq!(polled.status, Status::Running);
    assert!(
        !polled.window.windows(13).any(|w| w == b"forged-output"),
        "write_output must be a no-op on managed jobs"
    );
    assert!(matches!(
        m.launch("should-not-fit"),
        Err(BgJobError::TooManyJobs { running: 1, max: 1 })
    ));

    // shutdown() must actually terminate the live process tree (not skip it as Exited,
    // and not call the ignored manual killer).
    let errs = m.shutdown().await;
    assert!(errs.is_empty(), "shutdown errors: {errs:?}");
    assert_eq!(job.status(), Status::Killed);
    assert_eq!(fake_killer_calls.load(Ordering::SeqCst), 0);
}
