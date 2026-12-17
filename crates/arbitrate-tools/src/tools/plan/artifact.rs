use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arbitrate_core::paths::Paths;
use arbitrate_state::atomic::ensure_dir_0700;

use crate::cancel::CancelSignal;

const MAX_ATTEMPTS: usize = 99;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Dynamically reads the active session ID when rendering plan snapshots.
pub type SessionIdSource = Arc<dyn Fn() -> String + Send + Sync>;

/// Session-bound writer for the human-readable snapshot of an approved plan.
pub struct Writer {
    directory: PathBuf,
    session_id: SessionIdSource,
    save: bool,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Writer {
    pub fn new(
        paths: &Paths,
        canonical_cwd: &Path,
        session_id: impl Into<String>,
        save: bool,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        let session_id = session_id.into();
        Self {
            directory: paths.project_plans(canonical_cwd),
            session_id: Arc::new(move || session_id.clone()),
            save,
            now,
        }
    }

    pub fn with_session_id_source(
        paths: &Paths,
        canonical_cwd: &Path,
        session_id: SessionIdSource,
        save: bool,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        Self {
            directory: paths.project_plans(canonical_cwd),
            session_id,
            save,
            now,
        }
    }

    pub fn write(
        &self,
        problem: &str,
        steps: &[String],
        why_now: &str,
        cancel: Option<&CancelSignal>,
    ) -> io::Result<Option<PathBuf>> {
        let cancelled = || cancel.is_some_and(CancelSignal::is_cancelled);
        if !self.save || cancelled() {
            return Ok(None);
        }
        if problem.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "problem is required",
            ));
        }
        super::super::propose::validate_steps(steps)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;

        let slug = slug(problem);
        let session_id = (self.session_id)();
        let contents = render(problem, steps, why_now, &slug, &session_id, (self.now)());
        if cancelled() {
            return Ok(None);
        }
        prepare_directory(&self.directory)?;
        let (temporary, mut file) = TempPath::create(&self.directory)?;
        let written = file
            .write_all(contents.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        written?;

        for n in 1..=MAX_ATTEMPTS {
            if cancelled() {
                return Ok(None);
            }
            let path = if n == 1 {
                self.directory.join(format!("{slug}.md"))
            } else {
                self.directory.join(format!("{slug}-{n}.md"))
            };
            match fs::hard_link(&temporary.0, &path) {
                Ok(()) => return Ok(Some(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "all plan snapshot names are occupied",
        ))
    }
}

fn prepare_directory(directory: &Path) -> io::Result<()> {
    match fs::symlink_metadata(directory) {
        Ok(meta) if !meta.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "invalid plans directory",
            ));
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    ensure_dir_0700(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(directory)?;
        dir.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

struct TempPath(PathBuf);

impl TempPath {
    fn create(directory: &Path) -> io::Result<(Self, File)> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }

        loop {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = directory.join(format!(".plan.{}.{id}.tmp", std::process::id()));
            match options.open(&path) {
                Ok(file) => {
                    let guard = Self(path);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if let Err(error) = file.set_permissions(fs::Permissions::from_mode(0o600))
                        {
                            drop(file);
                            return Err(error);
                        }
                    }
                    return Ok((guard, file));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn slug(problem: &str) -> String {
    const STOPWORDS: &[&str] = &[
        "the", "an", "and", "or", "but", "is", "are", "was", "were", "be", "been", "being", "have",
        "has", "had", "do", "does", "did", "will", "would", "could", "should", "may", "might",
        "must", "can", "of", "in", "on", "at", "to", "for", "with", "by", "from", "as", "into",
        "that", "this", "these", "those", "we", "our", "us", "you", "your", "it", "its", "they",
        "them", "their", "so", "if", "than", "then", "such",
    ];
    let lower = problem.to_ascii_lowercase();
    let words = lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| word.len() >= 2 && !STOPWORDS.contains(word))
        .take(5)
        .collect::<Vec<_>>();
    let slug = words.join("-");
    if slug.is_empty() {
        return "plan".into();
    }
    let slug = &slug[..slug.len().min(120)];
    let slug = slug.trim_end_matches('-');
    let is_device = matches!(slug, "con" | "prn" | "aux" | "nul")
        || ((slug.starts_with("com") || slug.starts_with("lpt"))
            && slug.len() == 4
            && matches!(slug.as_bytes()[3], b'1'..=b'9'));
    if is_device {
        format!("plan-{slug}")
    } else {
        slug.into()
    }
}

fn render(
    problem: &str,
    steps: &[String],
    why_now: &str,
    slug: &str,
    sid: &str,
    now: i64,
) -> String {
    let mut session = String::from("\"");
    for ch in sid.chars() {
        match ch {
            '"' => session.push_str("\\\""),
            '\\' => session.push_str("\\\\"),
            '\n' => session.push_str("\\n"),
            '\r' => session.push_str("\\r"),
            '\t' => session.push_str("\\t"),
            '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}' | '\u{feff}' => {
                let _ = write!(session, "\\u{:04x}", u32::from(ch));
            }
            _ => session.push(ch),
        }
    }
    session.push('"');
    let title = slug.replace('-', " ");
    let mut text = format!(
        "---\nschema_version: 1\nsession_id: {session}\ncreated_at: {now}\nsource: \"propose\"\n---\n\n# {title}\n\n## Problem\n\n{}\n\n## Steps\n\n",
        problem.trim(),
    );
    for (index, step) in steps.iter().enumerate() {
        let _ = writeln!(text, "{}. {}", index + 1, step.trim());
    }
    if !why_now.trim().is_empty() {
        let _ = writeln!(text, "\n## Why now\n\n{}", why_now.trim());
    }
    text
}
