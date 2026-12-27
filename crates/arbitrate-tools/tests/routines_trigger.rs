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
        program: PathBuf::from("powershell.exe"),
        args: vec![
            "-NoProfile".into(),
            "-Command".into(),
            "Start-Sleep -Seconds 30".into(),
        ],
        cwd: None,
        env: None,
    }
}

fn write_trigger_with_mtime(path: &Path, body: &str, mtime: SystemTime) {
    std::fs::write(path, body).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_times(FileTimes::new().set_modified(mtime)).unwrap();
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
    // Ignored: subdir & non-.json.
    std::fs::create_dir_all(triggers_dir.join("sub.json")).unwrap();
    write_trigger_with_mtime(&triggers_dir.join("readme.txt"), "ignore", old_mtime);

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
    // Non-JSON untouched.
    assert!(triggers_dir.join("readme.txt").exists());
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

    // 2. Timeout -> kills child, records killed, dispatches trigger.killed.
    write_trigger_with_mtime(
        &triggers_dir.join("slow.json"),
        r#"{"trigger_id":"slow-1","prompt":"sleep"}"#,
        old_mtime,
    );
    let hook_events = Arc::new(Mutex::new(Vec::<String>::new()));
    let h_clone = Arc::clone(&hook_events);
    let dispatched = process_triggers(TriggerProcessContext {
        triggers_dir: &triggers_dir,
        runs_dir: &runs_dir,
        now_secs,
        now_system: now_sys,
        run_timeout: Duration::from_millis(200),
        subprocess: Arc::new(|_, _| Ok(sleep_spec())),
        notifier: None,
        webhook: Some(Arc::new(move |ev, _, _| {
            h_clone.lock().unwrap().push(ev.to_owned());
        })),
        speaker: None,
        cancel: None,
    })
    .await
    .unwrap();
    assert_eq!(dispatched, 1);
    assert!(!triggers_dir.join("slow.json").exists());
    assert_eq!(hook_events.lock().unwrap().as_slice(), ["trigger.killed"]);
}
