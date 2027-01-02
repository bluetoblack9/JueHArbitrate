use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use arbitrate_surfaces::controlplane::speaker::{
    Speaker, SpeakerConfig, SpeakerError, VoicePlayer, VoiceTts, read_voice_usage,
};
use arbitrate_surfaces::controlplane::{BoxFuture, ConvID};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};

const NOW: i64 = 1_700_000_000;
const WAV: &[u8] = b"RIFF\x24\x00\x00\x00WAVEfmt fixture";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let nonce = u64::from_ne_bytes(arbitrate_state::atomic::random_bytes_8().unwrap());
        let dir = std::env::temp_dir().join(format!("arbitrate-speaker-{nonce:x}"));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn config(&self, tts: Arc<dyn VoiceTts>) -> SpeakerConfig {
        SpeakerConfig {
            tts: Some(tts),
            voice_dir: Some(self.0.join("voice")),
            usage_file: Some(self.usage()),
            clock: Some(Arc::new(|| NOW)),
            ..Default::default()
        }
    }

    fn usage(&self) -> PathBuf {
        self.0.join("voice-usage.jsonl")
    }

    fn files(&self) -> Vec<PathBuf> {
        let entries = match fs::read_dir(self.0.join("voice")) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return vec![],
            Err(err) => panic!("{err}"),
        };
        entries.map(|entry| entry.unwrap().path()).collect()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Tts {
    texts: Mutex<Vec<String>>,
    fail: bool,
}

impl VoiceTts for Tts {
    fn synthesize<'a>(
        &'a self,
        _cancel: CancelSignal,
        text: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(async move {
            self.texts.lock().unwrap().push(text.into());
            if self.fail {
                return Err("fixture synthesis error".into());
            }
            Ok(WAV.to_vec())
        })
    }
}

fn conv(native: &str) -> ConvID {
    ConvID::new("fake", native).unwrap()
}

fn speaker_requires_tts() {
    assert!(Speaker::new(SpeakerConfig::default()).is_err());
}

#[tokio::main(flavor = "current_thread")]
async fn blank_text_leaves_no_files_or_attempts() {
    let dir = TempDir::new();
    let tts = Arc::new(Tts::default());
    let speaker = Speaker::new(dir.config(tts.clone())).unwrap();
    let (_stop, cancel) = CancelSource::new();
    speaker
        .speak(cancel, &conv("room"), " \t\n ")
        .await
        .unwrap();
    assert!(tts.texts.lock().unwrap().is_empty());
    assert!(!dir.usage().exists());
    assert!(!dir.0.join("voice").exists());
}

#[tokio::main(flavor = "current_thread")]
async fn fallback_wav_is_private_and_records_billed_usage() {
    let dir = TempDir::new();
    let tts = Arc::new(Tts::default());
    let speaker = Speaker::new(dir.config(tts.clone())).unwrap();
    let (_stop, cancel) = CancelSource::new();
    let key = conv(&format!("a/汉\\{}", "x".repeat(200)));
    speaker.speak(cancel, &key, "  汉A\n ").await.unwrap();
    assert_eq!(*tts.texts.lock().unwrap(), ["汉A"]);
    let files = dir.files();
    assert_eq!(files.len(), 1);
    let basename = files[0].file_name().unwrap().to_str().unwrap();
    assert!(
        basename.starts_with(&format!("speak-fake_a___{}-1700000000-", "x".repeat(39))),
        "{basename}"
    );
    assert!(basename.ends_with(".wav"));
    assert_eq!(fs::read(&files[0]).unwrap(), WAV);
    let raw = fs::read_to_string(dir.usage()).unwrap();
    let mut row: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let cost = row.as_object_mut().unwrap().remove("cost_usd").unwrap();
    assert!((cost.as_f64().unwrap() - 0.000135).abs() < 1e-12);
    assert_eq!(
        row,
        serde_json::json!({
            "schema_version": 1, "ts": NOW, "conv": key.as_str(), "billable_chars": 3,
            "outcome": "wav_fallback"
        })
    );
    assert!(!raw.contains("汉A"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&files[0], &dir.usage()] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            fs::metadata(dir.0.join("voice"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
}

#[tokio::main(flavor = "current_thread")]
async fn throttle_uses_independent_sliding_windows_and_default_for_nonpositive_limits() {
    for limit in [0, -1] {
        let dir = TempDir::new();
        let tts = Arc::new(Tts::default());
        let clock = Arc::new(AtomicI64::new(NOW));
        let mut config = dir.config(tts.clone());
        config.limit = limit;
        config.clock = Some(Arc::new({
            let clock = clock.clone();
            move || clock.load(Ordering::Relaxed)
        }));
        let speaker = Speaker::new(config).unwrap();
        let (_stop, cancel) = CancelSource::new();
        let key = conv("room");
        for offset in [0, 10, 20] {
            clock.store(NOW + offset, Ordering::Relaxed);
            speaker.speak(cancel.clone(), &key, "ok").await.unwrap();
        }
        clock.store(NOW + 59, Ordering::Relaxed);
        assert!(matches!(
            speaker.speak(cancel.clone(), &key, "drop").await,
            Err(SpeakerError::Throttled)
        ));
        speaker
            .speak(cancel.clone(), &conv("other"), "other")
            .await
            .unwrap();
        clock.store(NOW + 60, Ordering::Relaxed);
        speaker.speak(cancel.clone(), &key, "renew").await.unwrap();
        assert!(matches!(
            speaker.speak(cancel, &key, "drop again").await,
            Err(SpeakerError::Throttled)
        ));
        assert_eq!(
            *tts.texts.lock().unwrap(),
            ["ok", "ok", "ok", "other", "renew"]
        );
    }
}

#[tokio::main(flavor = "current_thread")]
async fn synthesis_failures_consume_quota_without_writing_usage() {
    let dir = TempDir::new();
    let tts = Arc::new(Tts {
        fail: true,
        ..Default::default()
    });
    let mut config = dir.config(tts.clone());
    config.limit = 1;
    let speaker = Speaker::new(config).unwrap();
    let (_stop, cancel) = CancelSource::new();
    let key = conv("room");
    let error = speaker
        .speak(cancel.clone(), &key, "first")
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("fixture synthesis error") && error.contains("fake:room"),
        "{error}"
    );
    assert!(matches!(
        speaker.speak(cancel, &key, "second").await,
        Err(SpeakerError::Throttled)
    ));
    assert_eq!(*tts.texts.lock().unwrap(), ["first"]);
    assert!(!dir.usage().exists());
    assert!(dir.files().is_empty());
}

#[tokio::main(flavor = "current_thread")]
async fn throttle_cap_preserves_current_window_on_admission() {
    let dir = TempDir::new();
    let tts = Arc::new(Tts {
        fail: true,
        ..Default::default()
    });
    let mut config = dir.config(tts);
    config.limit = 2;
    let speaker = Speaker::new(config).unwrap();
    let (_stop, cancel) = CancelSource::new();
    for n in 0..4096 {
        let key = conv(&n.to_string());
        assert!(matches!(
            speaker.speak(cancel.clone(), &key, "fill").await,
            Err(SpeakerError::Synthesis { .. })
        ));
    }
    let key = conv("0");
    assert!(matches!(
        speaker.speak(cancel.clone(), &key, "wipe").await,
        Err(SpeakerError::Synthesis { .. })
    ));
    assert!(matches!(
        speaker.speak(cancel.clone(), &key, "retained").await,
        Err(SpeakerError::Throttled)
    ));
    let old = conv("1");
    for _ in 0..2 {
        assert!(matches!(
            speaker.speak(cancel.clone(), &old, "new quota").await,
            Err(SpeakerError::Synthesis { .. })
        ));
    }
}

struct Player {
    fail: bool,
    ready: Option<Arc<tokio::sync::Notify>>,
}

impl VoicePlayer for Player {
    fn play<'a>(
        &'a self,
        cancel: CancelSignal,
        path: &'a Path,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            assert_eq!(fs::read(path).unwrap(), WAV);
            if let Some(ready) = &self.ready {
                ready.notify_one();
                cancel.cancelled().await;
                return Err("cancelled".into());
            }
            if self.fail {
                return Err("fixture device busy".into());
            }
            Ok(())
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn playback_delivery_controls_file_retention() {
    for (fail, clips, outcome) in [(false, 0, "played"), (true, 1, "wav_fallback")] {
        let dir = TempDir::new();
        let mut config = dir.config(Arc::new(Tts::default()));
        config.player = Some(Arc::new(Player { fail, ready: None }));
        let speaker = Speaker::new(config).unwrap();
        let (_stop, cancel) = CancelSource::new();
        speaker.speak(cancel, &conv("room"), "hello").await.unwrap();
        assert_eq!(dir.files().len(), clips);
        let raw = fs::read_to_string(dir.usage()).unwrap();
        let row: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(row["outcome"], outcome);
    }
}

#[tokio::main(flavor = "current_thread")]
async fn cancellation_during_playback_retains_wav() {
    let dir = TempDir::new();
    let ready = Arc::new(tokio::sync::Notify::new());
    let mut config = dir.config(Arc::new(Tts::default()));
    config.player = Some(Arc::new(Player {
        fail: false,
        ready: Some(ready.clone()),
    }));
    let speaker = Arc::new(Speaker::new(config).unwrap());
    let (stop, parent) = CancelSource::new();
    let (_child, cancel) = parent.child();
    let task = tokio::spawn(async move { speaker.speak(cancel, &conv("room"), "hello").await });
    tokio::time::timeout(std::time::Duration::from_secs(3), ready.notified())
        .await
        .unwrap();
    stop.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(dir.files().len(), 1);
    let raw = fs::read_to_string(dir.usage()).unwrap();
    let row: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(row["outcome"], "wav_fallback");
}

#[tokio::main(flavor = "current_thread")]
async fn wav_and_ledger_write_failures_have_distinct_results() {
    let dir = TempDir::new();
    let blocked = dir.0.join("blocked");
    fs::write(&blocked, b"existing file").unwrap();
    let (_stop, cancel) = CancelSource::new();
    let key = conv("room");

    let mut config = dir.config(Arc::new(Tts::default()));
    config.voice_dir = Some(blocked.clone());
    let speaker = Speaker::new(config).unwrap();
    assert!(matches!(
        speaker.speak(cancel.clone(), &key, "hello").await,
        Err(SpeakerError::ClipWrite { .. })
    ));
    assert!(!dir.usage().exists());
    assert_eq!(fs::read(&blocked).unwrap(), b"existing file");

    let mut config = dir.config(Arc::new(Tts::default()));
    config.usage_file = Some(blocked.join("usage"));
    let speaker = Speaker::new(config).unwrap();
    speaker.speak(cancel, &key, "hello").await.unwrap();
    assert_eq!(fs::read(&dir.files()[0]).unwrap(), WAV);
}

#[tokio::main(flavor = "current_thread")]
async fn concurrent_deliveries_keep_distinct_clips_and_whole_rows() {
    let dir = TempDir::new();
    // Use independent instances aimed at the same directory and ledger.
    let tts = Arc::new(Tts::default());
    let speakers: Vec<_> = (0..2)
        .map(|_| {
            let mut config = dir.config(tts.clone());
            config.limit = 32;
            Arc::new(Speaker::new(config).unwrap())
        })
        .collect();
    let (_stop, cancel) = CancelSource::new();
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..32 {
        let speaker = speakers[index % speakers.len()].clone();
        let signal = cancel.clone();
        tasks.spawn(async move { speaker.speak(signal, &conv("room"), "hello").await });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap().unwrap();
    }
    let files = dir.files();
    assert_eq!(files.len(), 32);
    assert!(files.iter().all(|path| fs::read(path).unwrap() == WAV));
    let report = read_voice_usage(&dir.usage()).unwrap();
    assert_eq!(report.rows.len(), 32);
    assert_eq!(report.bad_lines, 0);
}

#[tokio::main(flavor = "current_thread")]
async fn reading_ledger_skips_bad_rows_and_accepts_future_appends() {
    let dir = TempDir::new();
    assert!(read_voice_usage(&dir.usage()).unwrap().rows.is_empty());
    fs::write(
        dir.usage(),
        concat!(
            "{\"schema_version\":1,\"ts\":9,\"conv\":\"fake:prior\",\"billable_chars\":2,\"cost_usd\":0.00009,\"outcome\":\"played\"}\n",
            "broken JSON\n",
            "{\"ts\":9,\"conv\":\"fake:prior\",\"billable_chars\":2,\"cost_usd\":0.00009,\"outcome\":\"played\"}\n",
            "{\"schema_version\":2,\"ts\":9,\"conv\":\"fake:prior\",\"billable_chars\":2,\"cost_usd\":0.00009,\"outcome\":\"played\"}\n",
            "{\"schema_version\":1,\"ts\":9,\"conv\":\"\",\"billable_chars\":2,\"cost_usd\":0.00009,\"outcome\":\"played\"}\n",
            "{\"schema_version\":1,\"ts\":9,\"conv\":\"fake:prior\",\"billable_chars\":2,\"outcome\":\"played\"}\n",
        ),
    ).unwrap();
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(dir.usage())
        .unwrap()
        .write_all(b"\xff\npartial tail")
        .unwrap();
    let speaker = Speaker::new(dir.config(Arc::new(Tts::default()))).unwrap();
    let (_stop, cancel) = CancelSource::new();
    speaker.speak(cancel, &conv("next"), "hello").await.unwrap();
    let report = read_voice_usage(&dir.usage()).unwrap();
    assert_eq!(report.bad_lines, 7);
    assert_eq!(report.rows.len(), 2);
    assert_eq!(report.rows[0].conv, conv("prior"));
    assert_eq!(report.rows[1].conv, conv("next"));
}

mod cp_stub;
#[path = "controlplane_speaker/fixture.rs"]
mod fixture;

fn main() -> std::process::ExitCode {
    fixture::maybe_run();
    cp_stub::run_harness(&[
        ("speaker_requires_tts", speaker_requires_tts),
        (
            "blank_text_leaves_no_files_or_attempts",
            blank_text_leaves_no_files_or_attempts,
        ),
        (
            "fallback_wav_is_private_and_records_billed_usage",
            fallback_wav_is_private_and_records_billed_usage,
        ),
        (
            "throttle_uses_independent_sliding_windows_and_default_for_nonpositive_limits",
            throttle_uses_independent_sliding_windows_and_default_for_nonpositive_limits,
        ),
        (
            "synthesis_failures_consume_quota_without_writing_usage",
            synthesis_failures_consume_quota_without_writing_usage,
        ),
        (
            "throttle_cap_preserves_current_window_on_admission",
            throttle_cap_preserves_current_window_on_admission,
        ),
        (
            "playback_delivery_controls_file_retention",
            playback_delivery_controls_file_retention,
        ),
        (
            "cancellation_during_playback_retains_wav",
            cancellation_during_playback_retains_wav,
        ),
        (
            "wav_and_ledger_write_failures_have_distinct_results",
            wav_and_ledger_write_failures_have_distinct_results,
        ),
        (
            "concurrent_deliveries_keep_distinct_clips_and_whole_rows",
            concurrent_deliveries_keep_distinct_clips_and_whole_rows,
        ),
        (
            "reading_ledger_skips_bad_rows_and_accepts_future_appends",
            reading_ledger_skips_bad_rows_and_accepts_future_appends,
        ),
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        (
            "system_player_cancellation_reaps_process_and_keeps_existing_clip",
            system_player_cancellation_reaps_process_and_keeps_existing_clip,
        ),
        (
            "routines::speech_writes_audio_and_usage_with_one_host_blocking_thread",
            routines::speech_writes_audio_and_usage_with_one_host_blocking_thread,
        ),
        (
            "routines::tick_speaks_terminal_cron_and_trigger_events_after_other_channels",
            routines::tick_speaks_terminal_cron_and_trigger_events_after_other_channels,
        ),
        (
            "routines::routine_speech_resolves_parent_cancellation_on_current_thread_runtime",
            routines::routine_speech_resolves_parent_cancellation_on_current_thread_runtime,
        ),
    ])
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "controlplane_speaker/process.rs"]
mod process;

#[path = "controlplane_speaker/routines.rs"]
mod routines;

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::main(flavor = "current_thread")]
async fn system_player_cancellation_reaps_process_and_keeps_existing_clip() {
    use arbitrate_surfaces::controlplane::speaker::default_player;
    use std::process::Command;
    use std::time::Duration;

    use fixture::CHILD_ROOT;
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let root = PathBuf::from(root);
        let speaker = Arc::new(
            Speaker::new(SpeakerConfig {
                tts: Some(Arc::new(Tts::default())),
                voice_dir: Some(root.join("voice")),
                usage_file: Some(root.join("usage")),
                player: Some(default_player().expect("fixture native player was not found")),
                clock: Some(Arc::new(|| NOW)),
                ..Default::default()
            })
            .unwrap(),
        );
        let (stop, cancel) = CancelSource::new();
        let task = tokio::spawn(async move { speaker.speak(cancel, &conv("room"), "hello").await });
        let args = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(args) = fs::read_to_string(root.join("player-args"))
                    && args.ends_with('\n')
                    && args.lines().count() == 3
                {
                    break args;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();

        let args = args.unwrap();
        let args: Vec<_> = args.lines().collect();
        assert_eq!(args[1], "1");
        let clip = Path::new(args[2]);
        assert_eq!(clip.parent().unwrap(), root.join("voice"));
        assert_ne!(
            clip.file_name().unwrap(),
            "speak-fake_room-1700000000-000001.wav"
        );
        assert_eq!(fs::read(clip).unwrap(), WAV);
        assert!(!process::process_exists(args[0]));
        return;
    }

    let dir = TempDir::new();
    let voice = dir.0.join("voice");
    arbitrate_state::atomic::ensure_dir_0700(&voice).unwrap();
    let old_clip = voice.join("speak-fake_room-1700000000-000001.wav");
    fs::write(&old_clip, b"old fallback").unwrap();
    let binary_dir = dir.0.join("bin with spaces");
    fs::create_dir(&binary_dir).unwrap();
    let player = binary_dir.join(if cfg!(target_os = "macos") {
        "afplay"
    } else {
        "aplay"
    });
    std::os::unix::fs::symlink(std::env::current_exe().unwrap(), player).unwrap();
    process::run(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "system_player_cancellation_reaps_process_and_keeps_existing_clip",
            ])
            .env(CHILD_ROOT, &dir.0)
            .env("PATH", binary_dir),
        &dir.0.join("player-test.log"),
        Duration::from_secs(30),
    );
    assert_eq!(fs::read(old_clip).unwrap(), b"old fallback");
    assert_eq!(dir.files().len(), 2);
}
