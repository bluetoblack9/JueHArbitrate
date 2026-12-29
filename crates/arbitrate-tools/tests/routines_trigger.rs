use std::fs::FileTimes;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arbitrate_tools::bgjob::SpawnSpec;
use arbitrate_tools::routines::subprocess::SubprocessFn;
use arbitrate_tools::routines::trigger::{
    TriggerProcessContext, parse_rfc3339_to_unix_secs, process_triggers, sanitize_display_id,
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("arbitrate-trig-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn ok_spec(msg: &str) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), format!("printf '%s\\n' '{msg}'")],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn ok_spec(msg: &str) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("cmd.exe"),
        args: vec!["/C".into(), format!("echo {msg}")],
        cwd: None,
        env: None,
    }
}

#[cfg(unix)]
fn sleep_spec() -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), "sleep 30".into()],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn sleep_spec() -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("cmd.exe"),
        args: vec!["/C".into(), "ping -n 30 127.0.0.1 >nul".into()],
        cwd: None,
        env: None,
    }
}

#[cfg(unix)]
fn sleep_with_ready_marker(marker: &Path) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec![
            "-c".into(),
            "printf ok > \"$1\"; sleep 30".into(),
            "sh".into(),
            marker.to_string_lossy().into_owned(),
        ],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn sleep_with_ready_marker(marker: &Path) -> SpawnSpec {
    let file_name = marker
        .file_name()
        .expect("ready marker must have a file name")
        .to_string_lossy();
    SpawnSpec {
        program: PathBuf::from("cmd.exe"),
        args: vec![
            "/C".into(),
            format!("echo ok>{file_name} & ping -n 30 127.0.0.1 >nul"),
        ],
        cwd: marker.parent().map(Path::to_path_buf),
        env: None,
    }
}

#[cfg(unix)]
fn fail_spec(code: i32) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), format!("exit {code}")],
        cwd: None,
        env: None,
    }
}

#[cfg(windows)]
fn fail_spec(code: i32) -> SpawnSpec {
    SpawnSpec {
        program: PathBuf::from("cmd.exe"),
        args: vec!["/C".into(), format!("exit /B {code}")],
        cwd: None,
        env: None,
    }
}

fn write_trigger_with_mtime(path: &Path, body: &str, mtime: SystemTime) {
    std::fs::write(path, body).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_times(FileTimes::new().set_modified(mtime)).unwrap();
}

#[tokio::test]
async fn a_trigger_that_cannot_be_consumed_is_not_launched() {
    let dir = TempDir::new().unwrap();
    let inbox = dir.path().join("triggers");
    let runs = dir.path().join("runs");
    std::fs::create_dir(&inbox).unwrap();
    let trigger = inbox.join("pending.json");
    let now = SystemTime::now();
    write_trigger_with_mtime(
        &trigger,
        r#"{"trigger_id":"pending","prompt":"only once"}"#,
        now - Duration::from_secs(5),
    );
    let dispatched = process_triggers(TriggerProcessContext {
        triggers_dir: &inbox,
        runs_dir: &runs,
        now_secs: now.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64,
        now_system: now,
        run_timeout: Duration::from_secs(5),
        subprocess: Arc::new(move |_, _| {
            // Withdraw the request between validation and actual admission.
            std::fs::remove_file(&trigger).unwrap();
            Ok(ok_spec("must not run"))
        }),
        notifier: None,
        webhook: None,
        speaker: None,
        cancel: None,
    })
    .await
    .unwrap();
    assert_eq!(dispatched, 0);
    assert_eq!(std::fs::read_dir(runs).unwrap().count(), 0);
}

#[test]
fn parse_rfc3339_supports_offsets_fractions_leap_years_and_rejects_invalid() {
    assert_eq!(
        parse_rfc3339_to_unix_secs("1970-01-01T00:00:00Z").unwrap(),
        0
    );
    assert_eq!(
        parse_rfc3339_to_unix_secs("1970-01-01t00:00:00z").unwrap(),
        0
    );
    assert_eq!(
        parse_rfc3339_to_unix_secs("1970-01-01 08:00:00+08:00").unwrap(),
        0
    );
    assert_eq!(
        parse_rfc3339_to_unix_secs("2026-01-21T10:30:45.123456Z").unwrap(),
        1_768_991_445
    );
    assert_eq!(
        parse_rfc3339_to_unix_secs("2026-01-21T05:00:45-05:30").unwrap(),
        1_768_991_445
    );
    assert_eq!(
        parse_rfc3339_to_unix_secs("2024-02-29T23:59:59Z").unwrap(),
        1_709_251_199
    );

    for bad in [
        "",
        "not-a-date",
        "2023-02-29T00:00:00Z", // non-leap year
        "2026-13-01T00:00:00Z",
        "2026-01-32T00:00:00Z",
        "2026-01-01T24:00:00Z",
        "2026-01-01T00:00:00", // missing offset
        "2026-01-01T00:00:00+25:00",
        "2026-01-01T00:00:00.Z", // empty fraction
    ] {
        assert!(
            parse_rfc3339_to_unix_secs(bad).is_err(),
            "expected error for {bad:?}"
        );
    }

    assert_eq!(sanitize_display_id("ok-123"), "ok-123");
    assert_eq!(sanitize_display_id("a\nb\rc\x07d"), "a b c d");
}

#[tokio::test]
async fn trigger_missing_dir_happy_ttl_malformed_fresh_future_and_non_json() {
    let dir = TempDir::new().unwrap();
    let triggers_dir = dir.path().join("triggers");
    let runs_dir = dir.path().join("runs");
    let now_secs: i64 = 1_780_000_000; // 2026-05-28T20:26:40Z
    let now_sys = UNIX_EPOCH + Duration::from_secs(now_secs as u64);
    let old_mtime = now_sys - Duration::from_secs(10);

    let sub_ok: SubprocessFn = Arc::new(|job, _| Ok(ok_spec(&format!("ran {}", job.name))));

    // Missing triggers dir is not an error.
    let n = process_triggers(TriggerProcessContext {
        triggers_dir: &triggers_dir,
        runs_dir: &runs_dir,
        now_secs,
        now_system: now_sys,
        run_timeout: Duration::from_secs(10),
        subprocess: Arc::clone(&sub_ok),
        notifier: None,
        webhook: None,
        speaker: None,
        cancel: None,
    })
    .await
    .unwrap();
    assert_eq!(n, 0);

    std::fs::create_dir_all(&triggers_dir).unwrap();
    // Ignored: subdir, symlink, & non-.json.
    std::fs::create_dir_all(triggers_dir.join("sub.json")).unwrap();
    write_trigger_with_mtime(&triggers_dir.join("readme.txt"), "ignore", old_mtime);
    #[cfg(unix)]
    {
        let sym_target = dir.path().join("outside-trigger.json");
        write_trigger_with_mtime(
            &sym_target,
            r#"{"trigger_id":"sym","prompt":"must skip"}"#,
            old_mtime,
        );
        std::os::unix::fs::symlink(&sym_target, triggers_dir.join("00-link.json")).unwrap();
    }

    // 1. Fresh (<1s) & future (mtime > now) -> silently skipped and left on disk.
    write_trigger_with_mtime(
        &triggers_dir.join("01-fresh.json"),
        r#"{"trigger_id":"fresh","prompt":"later"}"#,
        now_sys,
    );
    write_trigger_with_mtime(
        &triggers_dir.join("02-future.json"),
        r#"{"trigger_id":"future","prompt":"later"}"#,
        now_sys + Duration::from_secs(30),
    );

    // 2. Malformed JSON, missing fields, invalid created_at -> quarantined to .malformed/.
    write_trigger_with_mtime(&triggers_dir.join("03-bad.json"), "{broken", old_mtime);
    write_trigger_with_mtime(
        &triggers_dir.join("04-missing.json"),
        r#"{"trigger_id":"only-id"}"#,
        old_mtime,
    );
    write_trigger_with_mtime(
        &triggers_dir.join("05-badts.json"),
        r#"{"trigger_id":"badts","prompt":"p","created_at":"not-rfc3339","ttl_minutes":5}"#,
        old_mtime,
    );

    // 3. TTL expired -> deleted, not run.
    write_trigger_with_mtime(
        &triggers_dir.join("06-expired.json"),
        r#"{"trigger_id":"exp","prompt":"stale","created_at":"2026-05-28T20:00:00Z","ttl_minutes":10}"#,
        old_mtime,
    );

    // 4. Valid non-expired triggers in deterministic order.
    write_trigger_with_mtime(
        &triggers_dir.join("07-a.json"),
        r#"{"trigger_id":"ci-1","prompt":"check A","created_at":"2026-05-28T20:25:00Z","ttl_minutes":10}"#,
        old_mtime,
    );
    write_trigger_with_mtime(
        &triggers_dir.join("08-b.json"),
        r#"{"trigger_id":"ci-2","prompt":"check B"}"#,
        old_mtime,
    );

    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let n_ev = Arc::clone(&events);
    let w_ev = Arc::clone(&events);
    let s_ev = Arc::clone(&events);

    let dispatched = process_triggers(TriggerProcessContext {
        triggers_dir: &triggers_dir,
        runs_dir: &runs_dir,
        now_secs,
        now_system: now_sys,
        run_timeout: Duration::from_secs(10),
        subprocess: sub_ok,
        notifier: Some(Arc::new(move |t, _| {
            n_ev.lock().unwrap().push(format!("notify:{t}"));
            Ok(())
        })),
        webhook: Some(Arc::new(move |ev, t, _| {
            w_ev.lock().unwrap().push(format!("webhook:{ev}:{t}"));
            Box::pin(async {})
        })),
        speaker: Some(Arc::new(move |ev, t, _| {
            s_ev.lock().unwrap().push(format!("speaker:{ev}:{t}"));
        })),
        cancel: None,
    })
    .await
    .unwrap();

    assert_eq!(dispatched, 2);
    // Fresh and future stay untouched.
    assert!(triggers_dir.join("01-fresh.json").exists());
    assert!(triggers_dir.join("02-future.json").exists());
    // Malformed quarantined.
    let malformed = triggers_dir.join(".malformed");
    assert!(malformed.join("03-bad.json").exists());
    assert!(malformed.join("04-missing.json").exists());
    assert!(malformed.join("05-badts.json").exists());
    // Expired & dispatched deleted.
    assert!(!triggers_dir.join("06-expired.json").exists());
    assert!(!triggers_dir.join("07-a.json").exists());
    assert!(!triggers_dir.join("08-b.json").exists());
    // Non-JSON & symlink untouched.
    assert!(triggers_dir.join("readme.txt").exists());
    #[cfg(unix)]
    assert!(triggers_dir.join("00-link.json").symlink_metadata().is_ok());
    // Never creates jobs.jsonl.
    assert!(!dir.path().join("jobs.jsonl").exists());

    let evs = events.lock().unwrap().clone();
    assert_eq!(
        evs,
        vec![
            "notify:arbitrate trigger: ci-1 (completed)",
            "webhook:trigger.completed:arbitrate trigger: ci-1 (completed)",
            "speaker:trigger.completed:arbitrate trigger: ci-1 (completed)",
            "notify:arbitrate trigger: ci-2 (completed)",
            "webhook:trigger.completed:arbitrate trigger: ci-2 (completed)",
            "speaker:trigger.completed:arbitrate trigger: ci-2 (completed)",
        ]
    );
}

#[tokio::test]
async fn trigger_build_failure_not_counted_and_timeout_records_killed() {
    let dir = TempDir::new().unwrap();
    let triggers_dir = dir.path().join("triggers");
    let runs_dir = dir.path().join("runs");
    std::fs::create_dir_all(&triggers_dir).unwrap();
    let now_secs: i64 = 1_780_000_000;
    let now_sys = UNIX_EPOCH + Duration::from_secs(now_secs as u64);
    let old_mtime = now_sys - Duration::from_secs(10);

    // 1. Subprocess build failure -> file deleted AND dispatched == 0.
    write_trigger_with_mtime(
        &triggers_dir.join("failbuild.json"),
        r#"{"trigger_id":"fb","prompt":"p"}"#,
        old_mtime,
    );
    let dispatched = process_triggers(TriggerProcessContext {
        triggers_dir: &triggers_dir,
        runs_dir: &runs_dir,
        now_secs,
        now_system: now_sys,
        run_timeout: Duration::from_secs(5),
        subprocess: Arc::new(|_, _| Err("build broken".into())),
        notifier: None,
        webhook: None,
        speaker: None,
        cancel: None,
    })
    .await
    .unwrap();
    assert_eq!(dispatched, 0);
    assert!(!triggers_dir.join("failbuild.json").exists());

    // 2. Spawn failure (NUL arg) -> file deleted AND dispatched == 0.
    write_trigger_with_mtime(
        &triggers_dir.join("failspawn.json"),
        r#"{"trigger_id":"fs","prompt":"p"}"#,
        old_mtime,
    );
    let dispatched = process_triggers(TriggerProcessContext {
        triggers_dir: &triggers_dir,
        runs_dir: &runs_dir,
        now_secs,
        now_system: now_sys,
        run_timeout: Duration::from_secs(5),
        subprocess: Arc::new(|_, _| {
            Ok(SpawnSpec {
                program: PathBuf::from("nonexistent"),
                args: vec!["bad\0arg".into()],
                cwd: None,
                env: None,
            })
        }),
        notifier: None,
        webhook: None,
        speaker: None,
        cancel: None,
    })
    .await
    .unwrap();
    assert_eq!(dispatched, 0);
    assert!(!triggers_dir.join("failspawn.json").exists());

    // 3. Non-zero exit -> trigger.failed sent to notifier, webhook, and speaker.
    write_trigger_with_mtime(
        &triggers_dir.join("nonzero.json"),
        r#"{"trigger_id":"nz-1","prompt":"fail"}"#,
        old_mtime,
    );
    let fail_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let f_n = Arc::clone(&fail_events);
    let f_w = Arc::clone(&fail_events);
    let f_s = Arc::clone(&fail_events);
    let dispatched = process_triggers(TriggerProcessContext {
        triggers_dir: &triggers_dir,
        runs_dir: &runs_dir,
        now_secs,
        now_system: now_sys,
        run_timeout: Duration::from_secs(5),
        subprocess: Arc::new(|_, _| Ok(fail_spec(3))),
        notifier: Some(Arc::new(move |t, _| {
            f_n.lock().unwrap().push(format!("notify:{t}"));
            Ok(())
        })),
        webhook: Some(Arc::new(move |ev, _, _| {
            f_w.lock().unwrap().push(format!("webhook:{ev}"));
            Box::pin(async {})
        })),
        speaker: Some(Arc::new(move |ev, _, _| {
            f_s.lock().unwrap().push(format!("speaker:{ev}"));
        })),
        cancel: None,
    })
    .await
    .unwrap();
    assert_eq!(dispatched, 1);
    assert!(!triggers_dir.join("nonzero.json").exists());
    assert_eq!(
        fail_events.lock().unwrap().as_slice(),
        [
            "notify:arbitrate trigger: nz-1 (failed)",
            "webhook:trigger.failed",
            "speaker:trigger.failed",
        ]
    );

    // 4. Timeout -> kills child, records killed("timeout"), dispatches trigger.killed to webhook + speaker.
    write_trigger_with_mtime(
        &triggers_dir.join("slow.json"),
        r#"{"trigger_id":"slow-1","prompt":"sleep"}"#,
        old_mtime,
    );
    let hook_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let h_clone = Arc::clone(&hook_events);
    let sp_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let s_clone = Arc::clone(&sp_events);
    let timeout_run_id = Arc::new(Mutex::new(String::new()));
    let timeout_run_id_c = Arc::clone(&timeout_run_id);
    let dispatched = process_triggers(TriggerProcessContext {
        triggers_dir: &triggers_dir,
        runs_dir: &runs_dir,
        now_secs,
        now_system: now_sys,
        run_timeout: Duration::from_millis(200),
        subprocess: Arc::new(move |_, run_id| {
            *timeout_run_id_c.lock().unwrap() = run_id.to_owned();
            Ok(sleep_spec())
        }),
        notifier: None,
        webhook: Some(Arc::new(move |ev, _, _| {
            h_clone.lock().unwrap().push(ev.to_owned());
            Box::pin(async {})
        })),
        speaker: Some(Arc::new(move |ev, _, _| {
            s_clone.lock().unwrap().push(ev.to_owned());
        })),
        cancel: None,
    })
    .await
    .unwrap();
    assert_eq!(dispatched, 1);
    assert!(!triggers_dir.join("slow.json").exists());
    assert_eq!(hook_events.lock().unwrap().as_slice(), ["trigger.killed"]);
    assert_eq!(sp_events.lock().unwrap().as_slice(), ["trigger.killed"]);
    let timeout_rec_id = timeout_run_id.lock().unwrap().clone();
    let timeout_rec =
        std::fs::read_to_string(runs_dir.join(format!("{timeout_rec_id}.jsonl"))).unwrap();
    let timeout_last: serde_json::Value =
        serde_json::from_str(timeout_rec.lines().last().unwrap()).unwrap();
    assert_eq!(timeout_last["event"], "killed");
    assert_eq!(timeout_last["reason"], "timeout");

    // 5. Cancellation during trigger run records killed("canceled") and skips remaining triggers.
    write_trigger_with_mtime(
        &triggers_dir.join("01-cancel-me.json"),
        r#"{"trigger_id":"c1","prompt":"sleep"}"#,
        old_mtime,
    );
    write_trigger_with_mtime(
        &triggers_dir.join("02-skip-after-cancel.json"),
        r#"{"trigger_id":"c2","prompt":"skip"}"#,
        old_mtime,
    );
    let ready_marker = dir.path().join("trigger-cancel.ready");
    let marker_for_spawn = ready_marker.clone();
    let marker_for_wait = ready_marker.clone();
    let cancel_run_id = Arc::new(Mutex::new(String::new()));
    let cancel_run_id_c = Arc::clone(&cancel_run_id);
    let (cancel_src, cancel_sig) = arbitrate_tools::cancel::CancelSource::new();
    tokio::spawn(async move {
        let start = std::time::Instant::now();
        while !marker_for_wait.exists() && start.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancel_src.cancel();
    });
    let dispatched = process_triggers(TriggerProcessContext {
        triggers_dir: &triggers_dir,
        runs_dir: &runs_dir,
        now_secs,
        now_system: now_sys,
        run_timeout: Duration::from_secs(30),
        subprocess: Arc::new(move |_, run_id| {
            *cancel_run_id_c.lock().unwrap() = run_id.to_owned();
            Ok(sleep_with_ready_marker(&marker_for_spawn))
        }),
        notifier: None,
        webhook: None,
        speaker: None,
        cancel: Some(cancel_sig),
    })
    .await
    .unwrap();
    assert!(
        ready_marker.exists(),
        "child must signal ready marker before cancellation"
    );
    assert_eq!(dispatched, 1);
    assert!(!triggers_dir.join("01-cancel-me.json").exists());
    assert!(
        triggers_dir.join("02-skip-after-cancel.json").exists(),
        "second trigger must be skipped after cancellation"
    );
    let cancel_rec_id = cancel_run_id.lock().unwrap().clone();
    let cancel_rec =
        std::fs::read_to_string(runs_dir.join(format!("{cancel_rec_id}.jsonl"))).unwrap();
    let cancel_last: serde_json::Value =
        serde_json::from_str(cancel_rec.lines().last().unwrap()).unwrap();
    assert_eq!(cancel_last["event"], "killed");
    assert_eq!(cancel_last["reason"], "canceled");
}
