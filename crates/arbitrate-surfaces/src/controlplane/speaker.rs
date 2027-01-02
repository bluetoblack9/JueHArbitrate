//! Optional outbound speech delivery and its local usage ledger.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use arbitrate_core::paths::{Paths, PathsError};
use arbitrate_core::pricing::tts_cost;
use arbitrate_deepseek::{Client, han::tts_billable_chars};
use arbitrate_state::atomic::{ensure_dir_0700, unix_now_secs};
use arbitrate_tools::cancel::CancelSignal;
use arbitrate_tools::routines::notify::SpeakerDispatcher;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::runtime::Handle;

use super::audio::AudioClient;
use super::bindings::ClockFn;
use super::frontend::{BoxFuture, ConvID};
use super::router::ReplySpeaker;

const DEFAULT_LIMIT: usize = 3;
const MAX_CONVERSATIONS: usize = 4096;
const NANOS_PER_SECOND: i128 = 1_000_000_000;
const WINDOW: i128 = 60 * NANOS_PER_SECOND;
const USAGE_SCHEMA_VERSION: u32 = 1;
static CLIP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Synthesize one complete WAV clip.
pub trait VoiceTts: Send + Sync {
    fn synthesize<'a>(
        &'a self,
        cancel: CancelSignal,
        text: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>, String>>;
}

/// DeepSeek WAV adapter. The default adapter reports client errors at synthesis time.
#[derive(Default)]
pub struct DeepSeekVoiceTts {
    client: AudioClient,
}

impl DeepSeekVoiceTts {
    /// Supply an existing client, including clients configured for offline tests.
    pub fn with_client(client: Client) -> Self {
        Self {
            client: AudioClient::with_client(client),
        }
    }
}

impl VoiceTts for DeepSeekVoiceTts {
    fn synthesize<'a>(
        &'a self,
        cancel: CancelSignal,
        text: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(self.client.tts(cancel, text))
    }
}

/// Play one file, returning after playback completes or the player has stopped on cancellation.
pub trait VoicePlayer: Send + Sync {
    fn play<'a>(
        &'a self,
        cancel: CancelSignal,
        path: &'a Path,
    ) -> BoxFuture<'a, Result<(), String>>;
}

struct CommandPlayer(PathBuf);

impl VoicePlayer for CommandPlayer {
    fn play<'a>(
        &'a self,
        cancel: CancelSignal,
        path: &'a Path,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err("playback cancelled".into());
            }
            // An absolute path remains an operand even if the configured directory starts with '-'.
            let path = std::path::absolute(path).map_err(|err| err.to_string())?;
            let mut child = Command::new(&self.0)
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|err| format!("{}: {err}", self.0.display()))?;
            let status = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    child.kill().await.map_err(|err| format!("{}: {err}", self.0.display()))?;
                    return Err("playback cancelled".into());
                }
                status = child.wait() => status.map_err(|err| format!("{}: {err}", self.0.display()))?,
            };
            if status.success() {
                Ok(())
            } else {
                Err(format!("{}: {status}", self.0.display()))
            }
        })
    }
}

/// Find the preferred native playback program in PATH.
pub fn default_player() -> Option<Arc<dyn VoicePlayer>> {
    #[cfg(target_os = "macos")]
    let candidates = ["afplay"].as_slice();
    #[cfg(target_os = "linux")]
    let candidates = ["paplay", "aplay"].as_slice();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let candidates: &[&str] = &[];
    let path = std::env::var_os("PATH")?;
    for name in candidates {
        for dir in std::env::split_paths(&path) {
            let program = dir.join(name);
            if is_executable(&program) {
                return Some(Arc::new(CommandPlayer(program)));
            }
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    meta.is_file()
}

/// Outbound speech settings. With no player, delivered WAVs stay on disk.
#[derive(Default)]
pub struct SpeakerConfig {
    pub tts: Option<Arc<dyn VoiceTts>>,
    pub player: Option<Arc<dyn VoicePlayer>>,
    pub voice_dir: Option<PathBuf>,
    pub usage_file: Option<PathBuf>,
    pub clock: Option<ClockFn>,
    pub limit: i32,
}

/// Errors that prevent speech delivery. Playback failures deliver a fallback WAV.
#[derive(Debug)]
pub enum SpeakerError {
    MissingTts,
    Paths(PathsError),
    Throttled,
    Cancelled,
    Synthesis { conv: ConvID, reason: String },
    ClipWrite { conv: ConvID, error: io::Error },
}

impl fmt::Display for SpeakerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingTts => f.write_str("speaker requires a TTS client"),
            Self::Paths(err) => write!(f, "speaker: resolve serve paths: {err}"),
            Self::Throttled => f.write_str("speaker throttled (per-conversation per-minute limit)"),
            Self::Cancelled => f.write_str("speech synthesis cancelled"),
            Self::Synthesis { conv, reason } => write!(f, "speak {conv}: tts: {reason}"),
            Self::ClipWrite { conv, error } => write!(f, "speak {conv}: write WAV: {error}"),
        }
    }
}

impl Error for SpeakerError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Paths(err) => Some(err),
            Self::ClipWrite { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// Shared sink for control-plane replies and routine notifications.
pub struct Speaker {
    tts: Arc<dyn VoiceTts>,
    player: Option<Arc<dyn VoicePlayer>>,
    voice_dir: PathBuf,
    usage_file: PathBuf,
    clock: Option<ClockFn>,
    started: Instant,
    limit: usize,
    recent: Mutex<HashMap<ConvID, Vec<i128>>>,
}

impl Speaker {
    /// Resolve defaults without creating directories or contacting the synthesizer.
    pub fn new(config: SpeakerConfig) -> Result<Self, SpeakerError> {
        let tts = config.tts.ok_or(SpeakerError::MissingTts)?;
        let (voice_dir, usage_file) = match (config.voice_dir, config.usage_file) {
            (Some(dir), Some(usage)) => (dir, usage),
            (dir, usage) => {
                let paths = Paths::resolve().map_err(SpeakerError::Paths)?;
                (
                    dir.unwrap_or_else(|| paths.serve_voice_dir()),
                    usage.unwrap_or_else(|| paths.serve_voice_usage()),
                )
            }
        };
        Ok(Self {
            tts,
            player: config.player,
            voice_dir,
            usage_file,
            clock: config.clock,
            started: Instant::now(),
            limit: usize::try_from(config.limit)
                .ok()
                .filter(|&limit| limit > 0)
                .unwrap_or(DEFAULT_LIMIT),
            recent: Mutex::new(HashMap::new()),
        })
    }

    /// Synthesize and deliver the trimmed text, charging an attempt before contacting TTS.
    pub async fn speak(
        &self,
        cancel: CancelSignal,
        conv: &ConvID,
        text: &str,
    ) -> Result<(), SpeakerError> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(SpeakerError::Cancelled);
        }
        if !self.allow(conv) {
            return Err(SpeakerError::Throttled);
        }
        let audio = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(SpeakerError::Cancelled),
            result = self.tts.synthesize(cancel.clone(), text) => result.map_err(|reason| {
                SpeakerError::Synthesis { conv: conv.clone(), reason }
            })?,
        };

        let dir = self.voice_dir.clone();
        let name = safe_name(conv.as_str());
        let ts = self.unix_now();
        let path = tokio::task::spawn_blocking(move || write_clip(&dir, &name, ts, &audio))
            .await
            .map_err(io::Error::other)
            .and_then(|result| result)
            .map_err(|error| SpeakerError::ClipWrite {
                conv: conv.clone(),
                error,
            })?;

        let outcome = if let Some(player) = self.player.as_ref().filter(|_| !cancel.is_cancelled())
        {
            match player.play(cancel, &path).await {
                Ok(()) => {
                    if let Err(err) = tokio::fs::remove_file(&path).await {
                        eprintln!(
                            "controlplane: speaker: remove played clip {}: {err}",
                            path.display()
                        );
                    }
                    UsageOutcome::Played
                }
                Err(err) => {
                    eprintln!("controlplane: speaker: {conv}: playback failed: {err}");
                    UsageOutcome::WavFallback
                }
            }
        } else {
            UsageOutcome::WavFallback
        };
        if outcome == UsageOutcome::WavFallback {
            eprintln!(
                "controlplane: speaker: {conv}: WAV written: {}",
                path.display()
            );
        }

        let chars = tts_billable_chars(text);
        let row = VoiceUsageRow {
            schema_version: USAGE_SCHEMA_VERSION,
            ts: self.unix_now(),
            conv: conv.clone(),
            billable_chars: chars as u64,
            cost_usd: tts_cost(chars as i64),
            outcome,
        };
        let usage = self.usage_file.clone();
        let result = tokio::task::spawn_blocking(move || append_usage(&usage, &row))
            .await
            .map_err(io::Error::other)
            .and_then(|result| result);
        if let Err(err) = result {
            eprintln!(
                "controlplane: speaker: usage log {}: {err}",
                self.usage_file.display()
            );
        }
        Ok(())
    }

    /// Adapt for the blocking callback slot awaited by the routine dispatcher.
    pub fn dispatcher(
        self: &Arc<Self>,
        runtime: Handle,
        cancel: CancelSignal,
    ) -> SpeakerDispatcher {
        let speaker = self.clone();
        Arc::new(move |event, title, body| {
            let Some(conv) = ConvID::new("routines", event) else {
                return;
            };
            let text = format!("{title} {body}");
            match runtime.block_on(speaker.speak(cancel.clone(), &conv, &text)) {
                Ok(()) | Err(SpeakerError::Throttled) => {}
                Err(err) => eprintln!("controlplane: speaker: notification {event}: {err}"),
            }
        })
    }

    fn unix_now(&self) -> i64 {
        self.clock
            .as_ref()
            .map_or_else(unix_now_secs, |clock| clock())
    }

    fn allow(&self, conv: &ConvID) -> bool {
        let mut recent = self.recent.lock().expect("speaker throttle lock poisoned");
        let now = self.clock.as_ref().map_or_else(
            || self.started.elapsed().as_nanos() as i128,
            |clock| i128::from(clock()) * NANOS_PER_SECOND,
        );
        let at_capacity = recent.len() >= MAX_CONVERSATIONS;
        let mut attempts = recent.remove(conv).unwrap_or_default();
        attempts.retain(|&when| now - when < WINDOW);
        let allowed = attempts.len() < self.limit;
        if allowed {
            if at_capacity {
                recent.clear();
            }
            attempts.push(now);
        }
        recent.insert(conv.clone(), attempts);
        allowed
    }
}

impl ReplySpeaker for Speaker {
    fn speak<'a>(
        &'a self,
        cancel: CancelSignal,
        conv: &'a ConvID,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.speak(cancel, conv, text)
                .await
                .map_err(|err| err.to_string())
        })
    }
}

fn safe_name(conv: &str) -> String {
    if conv.is_empty() {
        return "conv".into();
    }
    conv.chars()
        .take(48)
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '-' => c,
            _ => '_',
        })
        .collect()
}

fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = &mut options;
    options
}

fn ensure_private_file(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

fn ensure_voice_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        use std::path::Component;

        let dir: PathBuf = dir.components().collect();
        if matches!(dir.components().next_back(), Some(Component::ParentDir)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid voice directory",
            ));
        }
        ensure_dir_0700(&dir)?;
        let handle = File::open(&dir)?;
        verify_open_path(&handle, &dir)?;
        handle.set_permissions(fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    ensure_dir_0700(dir)
}

#[cfg(unix)]
fn verify_open_path(file: &File, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let named = fs::symlink_metadata(path)?;
    let held = file.metadata()?;
    if named.file_type().is_symlink() || (named.dev(), named.ino()) != (held.dev(), held.ino()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsafe voice storage path",
        ));
    }
    Ok(())
}

fn write_clip(dir: &Path, name: &str, ts: i64, audio: &[u8]) -> io::Result<PathBuf> {
    ensure_voice_dir(dir)?;
    loop {
        let seq = CLIP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("speak-{name}-{ts}-{seq:06}.wav"));
        let mut file = match private_options().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        };
        let result = ensure_private_file(&file).and_then(|()| file.write_all(audio));
        drop(file);
        if let Err(err) = result {
            let _ = fs::remove_file(&path);
            return Err(err);
        }
        return Ok(path);
    }
}

/// What the host delivered after successful synthesis and WAV creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageOutcome {
    Played,
    WavFallback,
}

/// One versioned billable speech delivery.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceUsageRow {
    pub schema_version: u32,
    pub ts: i64,
    pub conv: ConvID,
    pub billable_chars: u64,
    pub cost_usd: f64,
    pub outcome: UsageOutcome,
}

/// Valid records in file order and the number of rejected lines.
#[derive(Debug, Default)]
pub struct VoiceUsageReport {
    pub rows: Vec<VoiceUsageRow>,
    pub bad_lines: usize,
}

fn append_usage(path: &Path, row: &VoiceUsageRow) -> io::Result<()> {
    let mut line = serde_json::to_vec(row)?;
    line.push(b'\n');
    if let Some(parent) = path.parent() {
        ensure_dir_0700(parent)?;
    }
    let mut file = private_options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    #[cfg(unix)]
    verify_open_path(&file, path)?;
    // Writers in this process and other processes serialize the complete append.
    file.lock()?;
    ensure_private_file(&file)?;
    if file.seek(SeekFrom::End(0))? > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut end = [0];
        file.read_exact(&mut end)?;
        if end != [b'\n'] {
            line.insert(0, b'\n');
        }
    }
    file.write_all(&line)
}

/// Read the telemetry log, reporting each bad row without exposing its raw contents.
pub fn read_voice_usage(path: &Path) -> io::Result<VoiceUsageReport> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(VoiceUsageReport::default()),
        Err(err) => return Err(err),
    };
    file.lock_shared()?;
    let mut report = VoiceUsageReport::default();
    for (index, line) in BufReader::new(file).split(b'\n').enumerate() {
        match serde_json::from_slice::<VoiceUsageRow>(&line?) {
            Ok(row) if row.schema_version == USAGE_SCHEMA_VERSION => report.rows.push(row),
            _ => {
                report.bad_lines += 1;
                eprintln!(
                    "controlplane: speaker: usage log {}: invalid line {}",
                    path.display(),
                    index + 1
                );
            }
        }
    }
    Ok(report)
}
