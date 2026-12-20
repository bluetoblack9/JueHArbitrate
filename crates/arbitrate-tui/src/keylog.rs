//! Opt-in diagnostic writer for raw terminal key events.

use std::{
    fs::{self, OpenOptions},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, SystemTime},
};

use crossterm::event::{KeyCode, KeyEvent};

use crate::{
    clipimage::{canonical_missing, contains},
    keynorm::raw_name,
};

pub struct KeyLog {
    events: Option<mpsc::Sender<(Duration, KeyEvent)>>,
    writer: Option<JoinHandle<()>>,
}

impl KeyLog {
    pub fn open(path: Option<&Path>, protected: &[PathBuf]) -> io::Result<Option<Self>> {
        let Some(path) = path.filter(|path| !path.as_os_str().is_empty()) else {
            return Ok(None);
        };
        let path = std::path::absolute(path)?;
        if !protected.is_empty() {
            // The logger never creates directories. Resolve the actual parent before
            // checking roots so missing/../link cannot become an unchecked alias.
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                return Ok(None);
            };
            let Ok(parent) = fs::canonicalize(parent) else {
                return Ok(None);
            };
            let target = parent.join(name);
            for root in protected {
                if contains(&target, &canonical_missing(root)?) {
                    return Ok(None);
                }
            }
            // Existing files can be hard-linked to a protected directory.
            if fs::symlink_metadata(&target).is_ok() {
                return Ok(None);
            }
        }
        let mut options = OpenOptions::new();
        options.append(true);
        if protected.is_empty() {
            options.create(true);
        } else {
            options.create_new(true);
        }
        let file = options.open(path)?;
        let started = now();
        let (send, receive) = mpsc::channel();
        let writer = thread::Builder::new()
            .name("arbitrate-keylog".into())
            .spawn(move || {
                let mut file = BufWriter::new(file);
                if writeln!(file, "--- keylog start {} ---", timestamp(started)).is_err() {
                    return;
                }
                for (time, event) in receive {
                    if write_event(&mut file, time, event)
                        .and_then(|()| file.flush())
                        .is_err()
                    {
                        return;
                    }
                }
            })?;
        Ok(Some(Self {
            events: Some(send),
            writer: Some(writer),
        }))
    }

    /// Route raw keyboard events here before normalization. Sensitive receivers
    /// and clipboard messages are filtered by the UI dispatcher.
    pub fn record(&self, event: KeyEvent) {
        if let Some(send) = &self.events {
            let _ = send.send((now(), event));
        }
    }
}

impl Drop for KeyLog {
    fn drop(&mut self) {
        self.events.take();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

fn now() -> Duration {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
}

fn timestamp(time: Duration) -> String {
    arbitrate_state::atomic::format_rfc3339_utc(time.as_secs() as i64)
}

fn write_event(file: &mut impl Write, time: Duration, event: KeyEvent) -> io::Result<()> {
    let secs = time.as_secs();
    let (code, text) = match event.code {
        KeyCode::Char(value) => (format!("{:#x}", u32::from(value)), value.to_string()),
        code => (format!("{code:?}"), String::new()),
    };
    writeln!(
        file,
        "{:02}:{:02}:{:02}.{:03} code={code} text={text:?} str={:?} mod={}",
        secs / 3_600 % 24,
        secs / 60 % 60,
        secs % 60,
        time.subsec_millis(),
        raw_name(event),
        event.modifiers.bits()
    )
}
