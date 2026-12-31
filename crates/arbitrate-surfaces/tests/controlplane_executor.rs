mod cp_stub;

use arbitrate_surfaces::controlplane::{
    DEFAULT_EXEC_MAX_PARALLEL, ExecRequest, Executor, ExecutorConfig, ExecutorError, RunEvent,
};
use arbitrate_tools::cancel::CancelSource;
use cp_stub::{TempDir, argv_has, maybe_run_stub, read_invocations, run_harness};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn main() -> ExitCode {
    maybe_run_stub();
    run_harness(&[
        ("executor_first_turn_happy", executor_first_turn_happy),
        ("executor_resume_round_trip", executor_resume_round_trip),
        ("executor_yolo_flag_passed", executor_yolo_flag_passed),
        ("executor_validates_request", executor_validates_request),
        ("executor_missing_binary", executor_missing_binary),
        (
            "executor_first_turn_boot_failure_no_retry",
            executor_first_turn_boot_failure_no_retry,
        ),
        ("executor_bad_id_self_heals", executor_bad_id_self_heals),
        (
            "executor_mid_run_error_restarts_fresh",
            executor_mid_run_error_restarts_fresh,
        ),
        (
            "executor_mid_run_error_first_turn_retries",
            executor_mid_run_error_first_turn_retries,
        ),
        (
            "executor_partial_exit_zero_retries",
            executor_partial_exit_zero_retries,
        ),
        ("executor_both_attempts_fail", executor_both_attempts_fail),
        ("executor_timeout_kills_tree", executor_timeout_kills_tree),
        (
            "executor_cancel_kills_process",
            executor_cancel_kills_process,
        ),
        (
            "executor_cancel_while_queued_never_starts",
            executor_cancel_while_queued_never_starts,
        ),
        (
            "executor_same_conv_serializes",
            executor_same_conv_serializes,
        ),
        ("executor_cross_conv_parallel", executor_cross_conv_parallel),
        ("executor_global_cap_queues", executor_global_cap_queues),
        (
            "executor_nonzero_with_agent_end_succeeds",
            executor_nonzero_with_agent_end_succeeds,
        ),
        (
            "run_stream_emit_sequence_liveness",
            run_stream_emit_sequence_liveness,
        ),
        (
            "run_stream_emit_cannot_mutate_result",
            run_stream_emit_cannot_mutate_result,
        ),
        (
            "run_delegates_to_run_stream_nil",
            run_delegates_to_run_stream_nil,
        ),
        (
            "run_stream_self_heal_emits_both_attempts",
            run_stream_self_heal_emits_both_attempts,
        ),
        (
            "run_stream_long_line_survives",
            run_stream_long_line_survives,
        ),
        (
            "run_stream_with_fifo_and_no_cross_run_interleaving",
            run_stream_with_fifo_and_no_cross_run_interleaving,
        ),
    ])
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
        .block_on(f)
}

fn stub_executor(
    stub_dir: &TempDir,
    extra_env: &[(&str, &str)],
    mutate: impl FnOnce(&mut ExecutorConfig),
) -> Executor {
    let mut env = vec![(
        "CP_STUB_DIR".to_owned(),
        stub_dir.path().display().to_string(),
    )];
    for (k, v) in extra_env {
        env.push(((*k).to_owned(), (*v).to_owned()));
    }
    let mut cfg = ExecutorConfig {
        binary: std::env::current_exe().expect("current_exe"),
        timeout: Duration::from_secs(15),
        env,
        ..ExecutorConfig::default()
    };
    mutate(&mut cfg);
    Executor::new(cfg)
}

fn req(conv: &str, dir: &TempDir, msg: &str) -> ExecRequest {
    ExecRequest {
        conv: conv.to_owned(),
        dir: dir.path().to_path_buf(),
        session_id: String::new(),
        message: msg.to_owned(),
        yolo: false,
    }
}

// Mirrors upstream TestExecutor_FirstTurnHappy.
fn executor_first_turn_happy() {
    block_on(async {
        let stub_dir = TempDir::new("happy-stub");
        let work_dir = TempDir::new("happy-work");
        let ex = stub_executor(&stub_dir, &[], |_| {});
        assert_eq!(ex.max_parallel(), DEFAULT_EXEC_MAX_PARALLEL);

        let (_src, sig) = CancelSource::new();
        let res = ex
            .run(sig, req("feishu:c1", &work_dir, "world"))
            .await
            .unwrap();
        assert_eq!(res.reply, "Hello world");
        assert_eq!(res.session_id, "S1");
        assert_eq!(res.attempts, 1);
        assert!(!res.context_reset);

        let invs = read_invocations(stub_dir.path());
        assert_eq!(invs.len(), 1);
        assert!(argv_has(&invs[0], "-p", "world"));
        assert!(argv_has(&invs[0], "--json", ""));
        assert!(argv_has(&invs[0], "--no-cron-tick", ""));
        assert!(!argv_has(&invs[0], "-resume", ""));
        assert!(!argv_has(&invs[0], "--yolo", ""));
        assert_eq!(
            fs::canonicalize(&invs[0].cwd).unwrap(),
            fs::canonicalize(work_dir.path()).unwrap()
        );
    });
}

// Mirrors upstream TestExecutor_ResumeRoundTrip.
fn executor_resume_round_trip() {
    block_on(async {
        let stub_dir = TempDir::new("resume-stub");
        let work_dir = TempDir::new("resume-work");
        let ex = stub_executor(&stub_dir, &[], |_| {});
        let (_src, sig) = CancelSource::new();

        let r1 = ex
            .run(sig.clone(), req("feishu:c1", &work_dir, "turn1"))
            .await
            .unwrap();
        assert_eq!(r1.session_id, "S1");

        let mut second = req("feishu:c1", &work_dir, "turn2");
        second.session_id = r1.session_id.clone();
        let r2 = ex.run(sig, second).await.unwrap();
        assert_eq!(r2.reply, "Hello turn2");
        assert_eq!(r2.session_id, "S1");
        assert_eq!(r2.attempts, 1);

        let invs = read_invocations(stub_dir.path());
        assert_eq!(invs.len(), 2);
        assert!(argv_has(&invs[1], "-resume", "S1"));
    });
}

// Mirrors upstream TestExecutor_YoloFlagPassed.
fn executor_yolo_flag_passed() {
    block_on(async {
        let stub_dir = TempDir::new("yolo-stub");
        let work_dir = TempDir::new("yolo-work");
        let ex = stub_executor(&stub_dir, &[], |_| {});
        let (_src, sig) = CancelSource::new();

        let mut r = req("feishu:c1", &work_dir, "go");
        r.yolo = true;
        ex.run(sig, r).await.unwrap();

        let invs = read_invocations(stub_dir.path());
        assert_eq!(invs.len(), 1);
        assert!(argv_has(&invs[0], "--yolo", ""));
    });
}

// Mirrors upstream TestExecutor_ValidatesRequest + embedded NUL safety.
fn executor_validates_request() {
    block_on(async {
        let stub_dir = TempDir::new("val-stub");
        let work_dir = TempDir::new("val-work");
        let ex = stub_executor(&stub_dir, &[], |_| {});
        let (_src, sig) = CancelSource::new();

        let bad_cases = [
            ExecRequest {
                conv: "".into(),
                dir: work_dir.path().to_path_buf(),
                session_id: "".into(),
                message: "hi".into(),
                yolo: false,
            },
            ExecRequest {
                conv: "feishu:c1".into(),
                dir: PathBuf::new(),
                session_id: "".into(),
                message: "hi".into(),
                yolo: false,
            },
            ExecRequest {
                conv: "feishu:c1".into(),
                dir: work_dir.path().to_path_buf(),
                session_id: "".into(),
                message: "   \t\n ".into(),
                yolo: false,
            },
            ExecRequest {
                conv: "feishu:c1".into(),
                dir: work_dir.path().to_path_buf(),
                session_id: "".into(),
                message: "hi\0--evil".into(),
                yolo: false,
            },
            ExecRequest {
                conv: "feishu:c1".into(),
                dir: work_dir.path().to_path_buf(),
                session_id: "S1\0bad".into(),
                message: "hi".into(),
                yolo: false,
            },
        ];

        for bad in bad_cases {
            let err = ex.run(sig.clone(), bad).await.unwrap_err();
            assert!(
                matches!(err, ExecutorError::InvalidRequest(_)),
                "expected InvalidRequest, got {err:?}"
            );
        }

        // Invalid env override key rejected before spawn.
        let bad_env_ex = Executor::new(ExecutorConfig {
            binary: std::env::current_exe().unwrap(),
            env: vec![("BAD=KEY".into(), "1".into())],
            ..ExecutorConfig::default()
        });
        let err = bad_env_ex
            .run(sig, req("feishu:c1", &work_dir, "hi"))
            .await
            .unwrap_err();
        assert!(matches!(err, ExecutorError::InvalidRequest(_)));

        assert!(read_invocations(stub_dir.path()).is_empty());
    });
}

// Mirrors upstream TestExecutor_MissingBinary.
fn executor_missing_binary() {
    block_on(async {
        let work_dir = TempDir::new("missing-bin");
        let missing = "/nonexistent/arbitrate-binary-that-does-not-exist";
        let ex = Executor::new(ExecutorConfig {
            binary: PathBuf::from(missing),
            timeout: Duration::from_secs(5),
            ..ExecutorConfig::default()
        });
        let (_src, sig) = CancelSource::new();
        let err = ex
            .run(sig, req("feishu:c1", &work_dir, "hello"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ExecutorError::Spawn { .. }),
            "expected Spawn, got {err:?}"
        );
        assert!(
            err.to_string().contains(missing),
            "error must name binary path, got: {err}"
        );
    });
}

// Mirrors upstream TestExecutor_FirstTurnBootFailureNoRetry.
fn executor_first_turn_boot_failure_no_retry() {
    block_on(async {
        let stub_dir = TempDir::new("bootfail-stub");
        let work_dir = TempDir::new("bootfail-work");
        let ex = stub_executor(
            &stub_dir,
            &[("CP_STUB_MODE", "first_turn_boot_fail")],
            |_| {},
        );
        let (_src, sig) = CancelSource::new();

        let err = ex
            .run(sig, req("feishu:c1", &work_dir, "hello"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ExecutorError::Failed { .. }),
            "expected Failed, got {err:?}"
        );
        assert!(err.to_string().contains("no API key configured"));
        assert_eq!(
            read_invocations(stub_dir.path()).len(),
            1,
            "first-turn empty-stdout boot failure must NOT retry"
        );
    });
}

// Mirrors upstream TestExecutor_BadIDSelfHeals.
fn executor_bad_id_self_heals() {
    block_on(async {
        let stub_dir = TempDir::new("badid-stub");
        let work_dir = TempDir::new("badid-work");
        let ex = stub_executor(&stub_dir, &[("CP_STUB_FAIL_FIRST", "badid")], |_| {});
        let (_src, sig) = CancelSource::new();

        let mut r = req("feishu:c1", &work_dir, "retry me");
        r.session_id = "stale-99".into();
        let res = ex.run(sig, r).await.unwrap();
        assert_eq!(res.reply, "Hello retry me");
        assert_eq!(res.session_id, "S2");
        assert_eq!(res.attempts, 2);
        assert!(res.context_reset);

        let invs = read_invocations(stub_dir.path());
        assert_eq!(invs.len(), 2);
        assert!(argv_has(&invs[0], "-resume", "stale-99"));
        assert!(!argv_has(&invs[1], "-resume", ""));
    });
}

// Mirrors upstream TestExecutor_MidRunErrorRestartsFresh.
fn executor_mid_run_error_restarts_fresh() {
    block_on(async {
        let stub_dir = TempDir::new("miderr-stub");
        let work_dir = TempDir::new("miderr-work");
        let ex = stub_executor(&stub_dir, &[("CP_STUB_FAIL_FIRST", "miderr")], |_| {});
        let (_src, sig) = CancelSource::new();

        let mut r = req("feishu:c1", &work_dir, "recover");
        r.session_id = "old-1".into();
        let res = ex.run(sig, r).await.unwrap();
        assert_eq!(res.reply, "Hello recover");
        assert_eq!(res.attempts, 2);
        assert!(res.context_reset);

        let invs = read_invocations(stub_dir.path());
        assert_eq!(invs.len(), 2);
        assert!(argv_has(&invs[0], "-resume", "old-1"));
        assert!(!argv_has(&invs[1], "-resume", ""));
    });
}

// Mirrors upstream TestExecutor_MidRunErrorFirstTurnRetries.
fn executor_mid_run_error_first_turn_retries() {
    block_on(async {
        let stub_dir = TempDir::new("miderr-first-stub");
        let work_dir = TempDir::new("miderr-first-work");
        let ex = stub_executor(&stub_dir, &[("CP_STUB_FAIL_FIRST", "miderr")], |_| {});
        let (_src, sig) = CancelSource::new();

        let res = ex
            .run(sig, req("feishu:c1", &work_dir, "fresh"))
            .await
            .unwrap();
        assert_eq!(res.reply, "Hello fresh");
        assert_eq!(res.attempts, 2);
        assert!(
            !res.context_reset,
            "first turn had no prior session so context_reset must remain false"
        );
    });
}

// Mirrors upstream TestExecutor_PartialExitZeroRetries.
fn executor_partial_exit_zero_retries() {
    block_on(async {
        let stub_dir = TempDir::new("partial0-stub");
        let work_dir = TempDir::new("partial0-work");
        let ex = stub_executor(
            &stub_dir,
            &[("CP_STUB_FAIL_FIRST", "partial_exit0")],
            |_| {},
        );
        let (_src, sig) = CancelSource::new();

        let res = ex
            .run(sig, req("feishu:c1", &work_dir, "ok"))
            .await
            .unwrap();
        assert_eq!(res.reply, "Hello ok");
        assert_eq!(res.attempts, 2);
        assert_eq!(read_invocations(stub_dir.path()).len(), 2);
    });
}

// Mirrors upstream TestExecutor_BothAttemptsFail.
fn executor_both_attempts_fail() {
    block_on(async {
        let stub_dir = TempDir::new("bothfail-stub");
        let work_dir = TempDir::new("bothfail-work");
        let ex = stub_executor(&stub_dir, &[("CP_STUB_MODE", "miderr")], |_| {});
        let (_src, sig) = CancelSource::new();

        let mut r = req("feishu:c1", &work_dir, "doom");
        r.session_id = "old".into();
        let err = ex.run(sig, r).await.unwrap_err();
        assert!(matches!(err, ExecutorError::Incomplete { .. }));
        assert!(
            err.to_string().contains("api auth failed"),
            "second attempt err_line must surface, got: {err}"
        );
        assert_eq!(read_invocations(stub_dir.path()).len(), 2);
    });
}

async fn wait_sentinels_ready(stub_dir: &Path) {
    let parent_ready = stub_dir.join("parent.ready");
    let grandchild_ready = stub_dir.join("grandchild.ready");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(parent_ready.is_file() && grandchild_ready.is_file()) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for hang_tree parent & grandchild sentinels"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_sentinels_live(stub_dir: &Path) {
    wait_sentinels_ready(stub_dir).await;
    // Confirm both OS exclusive file locks are actively held while processes are live.
    for name in ["parent", "grandchild"] {
        let lock_path = stub_dir.join(format!("{name}.lock"));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .expect("open live sentinel lock");
        assert!(
            file.try_lock().is_err(),
            "{name} sentinel lock should be held while process is running"
        );
    }
}

async fn assert_sentinels_released(stub_dir: &Path) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    for name in ["parent", "grandchild"] {
        let lock_path = stub_dir.join(format!("{name}.lock"));
        loop {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock_path)
                .expect("open post-kill sentinel lock");
            if file.try_lock().is_ok() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{name} process still holds OS lock after process-tree kill"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }
}

// Mirrors upstream TestExecutor_TimeoutKillsTree (pure-std OS file-lock sentinel: Unix + Windows + sandbox).
fn executor_timeout_kills_tree() {
    block_on(async {
        let stub_dir = TempDir::new("timeout-stub");
        let work_dir = TempDir::new("timeout-work");

        let ex = stub_executor(&stub_dir, &[("CP_STUB_MODE", "hang_tree")], |c| {
            // Ample headroom (2s) so stub + grandchild both acquire locks on slow CI runners
            // before timeout fires; wait_sentinels_ready avoids racing try_lock against kill.
            c.timeout = Duration::from_millis(2000);
        });

        let stub_path = stub_dir.path().to_path_buf();
        let ready_task = tokio::spawn(async move {
            wait_sentinels_ready(&stub_path).await;
        });

        let (_src, sig) = CancelSource::new();
        let err = ex
            .run(sig, req("feishu:c1", &work_dir, "hang"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ExecutorError::Timeout(_)),
            "expected Timeout, got {err:?}"
        );
        assert_eq!(
            read_invocations(stub_dir.path()).len(),
            1,
            "timeout must NOT retry"
        );

        ready_task
            .await
            .expect("both parent & grandchild must have acquired locks before timeout");
        assert_sentinels_released(stub_dir.path()).await;
    });
}

// Mirrors upstream TestExecutor_CancelKillsProcess (pure-std OS file-lock sentinel: Unix + Windows + sandbox).
fn executor_cancel_kills_process() {
    block_on(async {
        let stub_dir = TempDir::new("cancel-stub");
        let work_dir = TempDir::new("cancel-work");

        let ex = Arc::new(stub_executor(
            &stub_dir,
            &[("CP_STUB_MODE", "hang_tree")],
            |c| {
                c.timeout = Duration::from_secs(30);
            },
        ));
        let (cancel_src, cancel_sig) = CancelSource::new();
        let ex_run = Arc::clone(&ex);
        let r = req("feishu:c1", &work_dir, "hang");
        let handle = tokio::spawn(async move { ex_run.run(cancel_sig, r).await });

        // Wait deterministically for BOTH stub and grandchild locks before cancelling.
        wait_sentinels_live(stub_dir.path()).await;

        cancel_src.cancel();
        let err = tokio::time::timeout(Duration::from_secs(10), handle)
            .await
            .expect("cancelled run did not finish")
            .unwrap()
            .unwrap_err();
        assert_eq!(err, ExecutorError::Cancelled);
        assert_eq!(read_invocations(stub_dir.path()).len(), 1);

        assert_sentinels_released(stub_dir.path()).await;
    });
}

// Mirrors upstream TestExecutor_CancelWhileQueuedNeverStarts.
fn executor_cancel_while_queued_never_starts() {
    block_on(async {
        let stub_dir = TempDir::new("queued-cancel-stub");
        let work_dir = TempDir::new("queued-cancel-work");

        let ex = Arc::new(stub_executor(
            &stub_dir,
            &[("CP_STUB_MODE", "hang_tree")],
            |c| c.timeout = Duration::from_secs(30),
        ));

        let (src1, sig1) = CancelSource::new();
        let ex1 = Arc::clone(&ex);
        let r1 = req("feishu:c1", &work_dir, "first");
        let h1 = tokio::spawn(async move { ex1.run(sig1, r1).await });

        wait_sentinels_live(stub_dir.path()).await;

        // Queue a second request on the SAME conv, then cancel it while waiting.
        let (src2, sig2) = CancelSource::new();
        let ex2 = Arc::clone(&ex);
        let r2 = req("feishu:c1", &work_dir, "second");
        let h2 = tokio::spawn(async move { ex2.run(sig2, r2).await });

        tokio::time::sleep(Duration::from_millis(80)).await;
        src2.cancel();
        let err2 = tokio::time::timeout(Duration::from_secs(3), h2)
            .await
            .expect("queued cancel did not return promptly")
            .unwrap()
            .unwrap_err();
        assert_eq!(err2, ExecutorError::Cancelled);

        // Now tear down first run and confirm only 1 invocation ever started.
        src1.cancel();
        let _ = h1.await.unwrap();
        assert_sentinels_released(stub_dir.path()).await;
        assert_eq!(read_invocations(stub_dir.path()).len(), 1);
    });
}

fn parse_timeline(stub_dir: &TempDir) -> Vec<(String, u64, u128)> {
    let raw = fs::read_to_string(stub_dir.path().join("timeline.log")).unwrap_or_default();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let parts: Vec<&str> = l.split_whitespace().collect();
            let kind = parts[0].to_owned();
            let n = parts[1].strip_prefix("n=").unwrap().parse::<u64>().unwrap();
            let ts = parts[2]
                .strip_prefix("ts=")
                .unwrap()
                .parse::<u128>()
                .unwrap();
            (kind, n, ts)
        })
        .collect()
}

// Mirrors upstream TestExecutor_SameConvSerializes.
fn executor_same_conv_serializes() {
    block_on(async {
        let stub_dir = TempDir::new("serial-stub");
        let work_dir = TempDir::new("serial-work");
        let ex = Arc::new(stub_executor(
            &stub_dir,
            &[("CP_STUB_SLEEP_MS", "200")],
            |c| c.max_parallel = 4,
        ));
        let (_src, sig) = CancelSource::new();

        let (r1, r2) = tokio::join!(
            ex.run(sig.clone(), req("feishu:same", &work_dir, "m1")),
            ex.run(sig, req("feishu:same", &work_dir, "m2")),
        );
        r1.unwrap();
        r2.unwrap();

        let events = parse_timeline(&stub_dir);
        assert_eq!(events.len(), 4);
        // Must see start, end, start, end with zero overlap.
        assert_eq!(events[0].0, "start");
        assert_eq!(events[1].0, "end");
        assert_eq!(events[0].1, events[1].1);
        assert_eq!(events[2].0, "start");
        assert_eq!(events[3].0, "end");
        assert_eq!(events[2].1, events[3].1);
    });
}

// Mirrors upstream TestExecutor_CrossConvParallel.
fn executor_cross_conv_parallel() {
    block_on(async {
        let stub_dir = TempDir::new("parallel-stub");
        let work_dir = TempDir::new("parallel-work");
        let ex = Arc::new(stub_executor(
            &stub_dir,
            &[("CP_STUB_SLEEP_MS", "350")],
            |c| c.max_parallel = 4,
        ));
        let (_src, sig) = CancelSource::new();

        let (r1, r2) = tokio::join!(
            ex.run(sig.clone(), req("feishu:c1", &work_dir, "a")),
            ex.run(sig, req("feishu:c2", &work_dir, "b")),
        );
        r1.unwrap();
        r2.unwrap();

        let events = parse_timeline(&stub_dir);
        assert_eq!(events.len(), 4);
        let mut active = 0usize;
        let mut max_active = 0usize;
        for (kind, _, _) in events {
            if kind == "start" {
                active += 1;
                max_active = max_active.max(active);
            } else {
                active -= 1;
            }
        }
        assert_eq!(max_active, 2, "distinct convs must overlap in parallel");
    });
}

// Mirrors upstream TestExecutor_GlobalCapQueues.
fn executor_global_cap_queues() {
    block_on(async {
        let stub_dir = TempDir::new("cap-stub");
        let work_dir = TempDir::new("cap-work");
        let ex = Arc::new(stub_executor(
            &stub_dir,
            &[("CP_STUB_SLEEP_MS", "250")],
            |c| c.max_parallel = 2,
        ));
        assert_eq!(ex.max_parallel(), 2);
        let (_src, sig) = CancelSource::new();

        let mut handles = Vec::new();
        for i in 0..4 {
            let ex_i = Arc::clone(&ex);
            let s = sig.clone();
            let r = req(&format!("feishu:c{i}"), &work_dir, &format!("m{i}"));
            handles.push(tokio::spawn(async move { ex_i.run(s, r).await }));
        }
        for h in handles {
            h.await.unwrap().unwrap();
        }

        let events = parse_timeline(&stub_dir);
        assert_eq!(events.len(), 8);
        let mut active = 0usize;
        let mut max_active = 0usize;
        for (kind, _, _) in events {
            if kind == "start" {
                active += 1;
                max_active = max_active.max(active);
            } else {
                active -= 1;
            }
        }
        assert!(
            max_active <= 2,
            "global max_parallel=2 exceeded: max_active={max_active}"
        );
        assert_eq!(max_active, 2, "expected 2 concurrent runs under cap=2");
    });
}

// Rust reinforcement covering executor.go:408-411 (agent_end salvaged despite non-zero exit).
fn executor_nonzero_with_agent_end_succeeds() {
    block_on(async {
        let stub_dir = TempDir::new("nonzero-ok-stub");
        let work_dir = TempDir::new("nonzero-ok-work");
        let ex = stub_executor(&stub_dir, &[("CP_STUB_MODE", "nonzero_agent_end")], |_| {});
        let (_src, sig) = CancelSource::new();

        let res = ex
            .run(sig, req("feishu:c1", &work_dir, "hi"))
            .await
            .unwrap();
        assert_eq!(res.reply, "salvaged");
        assert_eq!(res.session_id, "S1");
        assert_eq!(res.attempts, 1);
    });
}

// Mirrors upstream TestRunStream_EmitSequenceLiveness.
fn run_stream_emit_sequence_liveness() {
    block_on(async {
        let stub_dir = TempDir::new("stream-live-stub");
        let work_dir = TempDir::new("stream-live-work");
        let ex = stub_executor(&stub_dir, &[("CP_STUB_MODE", "stream_batches")], |_| {});
        let (_src, sig) = CancelSource::new();

        let mut events: Vec<(RunEvent, Instant)> = Vec::new();
        let res = ex
            .run_stream(
                sig,
                req("feishu:c1", &work_dir, "hi"),
                Some(|ev: RunEvent| {
                    events.push((ev, Instant::now()));
                }),
            )
            .await
            .unwrap();
        let finished_at = Instant::now();

        assert_eq!(res.reply, "Hello world");
        assert_eq!(res.session_id, "SB");

        let got_types: Vec<&str> = events.iter().map(|(e, _)| e.kind.as_str()).collect();
        assert_eq!(
            got_types,
            vec![
                "agent_start",
                "turn_start",
                "text_delta",
                "reasoning_delta",
                "text_delta",
                "text_delta",
                "tool_start",
                "tool_end",
                "turn_end",
                "agent_end",
            ]
        );
        // First event must arrive well before the 400ms gap finishes (live streaming, not buffered).
        let first_gap = finished_at.saturating_duration_since(events[0].1);
        assert!(
            first_gap >= Duration::from_millis(200),
            "events appeared buffered until exit (gap={first_gap:?})"
        );
    });
}

// Mirrors upstream TestRunStream_EmitCannotMutateResult.
fn run_stream_emit_cannot_mutate_result() {
    block_on(async {
        let stub_dir = TempDir::new("stream-ro-stub");
        let work_dir = TempDir::new("stream-ro-work");
        let ex = stub_executor(&stub_dir, &[], |_| {});
        let (_src, sig) = CancelSource::new();

        let mut seen = 0usize;
        let res = ex
            .run_stream(
                sig,
                req("feishu:c1", &work_dir, "immutable"),
                Some(|mut ev: RunEvent| {
                    seen += 1;
                    ev.delta = "CORRUPTED".into();
                    ev.session_id = "EVIL".into();
                }),
            )
            .await
            .unwrap();
        assert!(seen >= 4);
        assert_eq!(res.reply, "Hello immutable");
        assert_eq!(res.session_id, "S1");
    });
}

// Mirrors upstream TestRun_DelegatesToRunStreamNil.
fn run_delegates_to_run_stream_nil() {
    block_on(async {
        let stub_dir1 = TempDir::new("deleg-1");
        let stub_dir2 = TempDir::new("deleg-2");
        let work_dir = TempDir::new("deleg-work");
        let ex1 = stub_executor(&stub_dir1, &[("CP_STUB_MODE", "stream_batches")], |_| {});
        let ex2 = stub_executor(&stub_dir2, &[("CP_STUB_MODE", "stream_batches")], |_| {});
        let (_src, sig) = CancelSource::new();

        let r1 = ex1
            .run(sig.clone(), req("feishu:c1", &work_dir, "same"))
            .await
            .unwrap();
        let r2 = ex2
            .run_stream::<fn(RunEvent)>(sig, req("feishu:c1", &work_dir, "same"), None)
            .await
            .unwrap();
        assert_eq!(r1, r2);
    });
}

// Mirrors upstream TestRunStream_SelfHealEmitsBothAttempts.
fn run_stream_self_heal_emits_both_attempts() {
    block_on(async {
        let stub_dir = TempDir::new("stream-heal-stub");
        let work_dir = TempDir::new("stream-heal-work");
        let ex = stub_executor(&stub_dir, &[("CP_STUB_FAIL_FIRST", "miderr")], |_| {});
        let (_src, sig) = CancelSource::new();

        let mut kinds = Vec::new();
        let mut r = req("feishu:c1", &work_dir, "healed");
        r.session_id = "stale".into();
        let res = ex
            .run_stream(sig, r, Some(|ev: RunEvent| kinds.push(ev.kind)))
            .await
            .unwrap();
        assert_eq!(res.attempts, 2);
        assert!(res.context_reset);
        assert_eq!(res.reply, "Hello healed");
        // Must see 2 agent_start events and the first attempt's error event before second agent_start.
        let starts: Vec<usize> = kinds
            .iter()
            .enumerate()
            .filter_map(|(i, k)| (k == "agent_start").then_some(i))
            .collect();
        assert_eq!(starts.len(), 2, "expected 2 agent_start events: {kinds:?}");
        let err_pos = kinds
            .iter()
            .position(|k| k == "error")
            .expect("error event");
        assert!(err_pos > starts[0] && err_pos < starts[1]);
    });
}

// Mirrors upstream TestRunStream_LongLineSurvives (220 KiB single JSONL line > 64 KiB cap).
fn run_stream_long_line_survives() {
    block_on(async {
        let stub_dir = TempDir::new("longline-stub");
        let work_dir = TempDir::new("longline-work");
        let ex = stub_executor(&stub_dir, &[("CP_STUB_MODE", "stream_longline")], |_| {});
        let (_src, sig) = CancelSource::new();

        let mut max_result_len = 0usize;
        let res = ex
            .run_stream(
                sig,
                req("feishu:c1", &work_dir, "big"),
                Some(|ev: RunEvent| {
                    if ev.kind == "tool_end" {
                        max_result_len = max_result_len.max(ev.result.len());
                    }
                }),
            )
            .await
            .unwrap();
        assert_eq!(res.reply, "done-long");
        assert_eq!(res.session_id, "SL");
        assert_eq!(max_result_len, 220 * 1024);
    });
}

// Rust reinforcement: run_stream_with drains all async events FIFO BEFORE releasing ConvGuard,
// preventing run #2's agent_start from interleaving before run #1's agent_end finishes.
fn run_stream_with_fifo_and_no_cross_run_interleaving() {
    block_on(async {
        let stub_dir = TempDir::new("async-fifo-stub");
        let work_dir = TempDir::new("async-fifo-work");
        let ex = Arc::new(stub_executor(&stub_dir, &[], |c| c.max_parallel = 4));
        let (_src, sig) = CancelSource::new();

        let log = Arc::new(Mutex::new(Vec::<String>::new()));

        let ex1 = Arc::clone(&ex);
        let sig1 = sig.clone();
        let log1 = Arc::clone(&log);
        let r1 = req("feishu:same", &work_dir, "one");
        let h1 = tokio::spawn(async move {
            ex1.run_stream_with(sig1, r1, move |ev| {
                let log = Arc::clone(&log1);
                async move {
                    if ev.kind == "agent_end" {
                        // Slow trailing async sink to verify ConvGuard stays held until drain finishes.
                        tokio::time::sleep(Duration::from_millis(120)).await;
                    }
                    log.lock().unwrap().push(format!("r1:{}", ev.kind));
                }
            })
            .await
            .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(20)).await;

        let ex2 = Arc::clone(&ex);
        let log2 = Arc::clone(&log);
        let r2 = req("feishu:same", &work_dir, "two");
        let h2 = tokio::spawn(async move {
            ex2.run_stream_with(sig, r2, move |ev| {
                let log = Arc::clone(&log2);
                async move {
                    log.lock().unwrap().push(format!("r2:{}", ev.kind));
                }
            })
            .await
            .unwrap()
        });

        let (res1, res2) = tokio::join!(h1, h2);
        assert_eq!(res1.unwrap().reply, "Hello one");
        assert_eq!(res2.unwrap().reply, "Hello two");

        let entries = log.lock().unwrap().clone();
        let r1_end = entries.iter().position(|e| e == "r1:agent_end").unwrap();
        let r2_start = entries.iter().position(|e| e == "r2:agent_start").unwrap();
        assert!(
            r1_end < r2_start,
            "run #2 started streaming before run #1 finished draining: {entries:?}"
        );
    });
}
