//! Platform clipboard commands for the terminal paste adapter.

use arbitrate_core::paths::{Paths, ROOT_DIR_NAME, canonical_project_root};
use arbitrate_tools::cancel::CancelSignal;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncReadExt, sink};
use tokio::process::Command;
use tokio::time::Instant;

const BUDGET: Duration = Duration::from_secs(3);
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const TEMP_LEAF: &str = "arbitrate-clipboard";
const WINDOWS_OUTPUT: &str = "SEEK_CLIPIMAGE_OUT";
const DARWIN_IMAGE: &str = r#"on run argv
    set outPath to item 1 of argv
    try
        set imgData to (the clipboard as «class PNGf»)
    on error
        return
    end try
    set fp to (open for access (POSIX file outPath) with write permission)
    try
        set eof fp to 0
        write imgData to fp
    end try
    close access fp
end run"#;
const WINDOWS_IMAGE: &str = "$ErrorActionPreference = 'Stop'; Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; $img = [System.Windows.Forms.Clipboard]::GetImage(); if ($null -eq $img) { exit 1 }; $img.Save($env:SEEK_CLIPIMAGE_OUT, [System.Drawing.Imaging.ImageFormat]::Png)";
const WINDOWS_TEXT: &str = "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); $t = Get-Clipboard -Raw; if ($null -ne $t) { [Console]::Write($t) }";

#[derive(Debug, Default)]
pub struct GrabOptions {
    pub command: Vec<OsString>,
    /// The cache root from `Paths::cache()`.
    pub cache_dir: PathBuf,
    pub no_save: bool,
    pub temp_root: Option<PathBuf>,
    pub protected_dirs: Vec<PathBuf>,
}

impl GrabOptions {
    /// Construct options from the host's resolved data directories and command override.
    pub fn for_host(
        paths: &Paths,
        sessions: Option<&Path>,
        canonical_project: &Path,
        no_save: bool,
        command_override: Option<&str>,
    ) -> Self {
        Self {
            command: command_override
                .unwrap_or_default()
                .split_whitespace()
                .map(OsString::from)
                .collect(),
            cache_dir: paths.cache(),
            no_save,
            temp_root: None,
            protected_dirs: vec![
                paths.root().to_owned(),
                sessions
                    .filter(|p| !p.as_os_str().is_empty())
                    .map_or_else(|| paths.sessions(), Path::to_owned),
                canonical_project.join(ROOT_DIR_NAME),
            ],
        }
    }

    /// Construct options using the host environment and resolved `SEEK_HOME`.
    pub fn from_env(paths: &Paths, canonical_project: &Path, no_save: bool) -> Self {
        let sessions = std::env::var_os("SEEK_SESSIONS_DIR").map(PathBuf::from);
        let command = std::env::var("SEEK_CLIPBOARD_IMAGE_CMD").ok();
        Self::for_host(
            paths,
            sessions.as_deref(),
            canonical_project,
            no_save,
            command.as_deref(),
        )
    }
}

#[derive(Debug)]
pub enum GrabError {
    ErrNoImage,
    ErrNoGrabber,
    Cancelled,
    Io(io::Error),
}

impl std::fmt::Display for GrabError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ErrNoImage => f.write_str("no clipboard image"),
            Self::ErrNoGrabber => f.write_str("no clipboard grabber"),
            Self::Cancelled => f.write_str("clipboard read cancelled"),
            Self::Io(err) => write!(f, "clipboard: {err}"),
        }
    }
}

impl std::error::Error for GrabError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for GrabError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageOutput {
    Argument,
    Stdout,
    Environment(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrabCommand {
    pub argv: &'static [&'static str],
    pub output: ImageOutput,
}

pub fn default_grab_command_for(os: &str) -> &'static [GrabCommand] {
    match os {
        "macos" | "darwin" => &[GrabCommand {
            argv: &["osascript", "-e", DARWIN_IMAGE],
            output: ImageOutput::Argument,
        }],
        "linux" => &[
            GrabCommand {
                argv: &["wl-paste", "--type", "image/png"],
                output: ImageOutput::Stdout,
            },
            GrabCommand {
                argv: &["xclip", "-selection", "clipboard", "-t", "image/png", "-o"],
                output: ImageOutput::Stdout,
            },
        ],
        "windows" => &[GrabCommand {
            argv: &[
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command",
                WINDOWS_IMAGE,
            ],
            output: ImageOutput::Environment(WINDOWS_OUTPUT),
        }],
        _ => &[],
    }
}

fn text_commands_for(os: &str) -> &'static [&'static [&'static str]] {
    match os {
        "macos" | "darwin" => &[&["pbpaste"]],
        "linux" => &[
            &["wl-paste", "--no-newline"],
            &["xclip", "-selection", "clipboard", "-o"],
        ],
        "windows" => &[&[
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-Command",
            WINDOWS_TEXT,
        ]],
        _ => &[],
    }
}

fn check_cancel(ctx: &CancelSignal) -> Result<(), GrabError> {
    if ctx.is_cancelled() {
        Err(GrabError::Cancelled)
    } else {
        Ok(())
    }
}

pub async fn grab(ctx: &CancelSignal, options: GrabOptions) -> Result<PathBuf, GrabError> {
    check_cancel(ctx)?;
    let defaults = default_grab_command_for(std::env::consts::OS);
    let commands: Vec<_> = if options.command.is_empty() {
        defaults
            .iter()
            .map(|spec| (spec.argv.iter().map(OsString::from).collect(), spec.output))
            .collect()
    } else {
        vec![(options.command.clone(), ImageOutput::Argument)]
    };
    let output = commands.first().ok_or(GrabError::ErrNoGrabber)?.1;
    let deadline = Instant::now() + BUDGET;
    let signal = ctx.clone();
    // A queued blocking job can outlive its caller. Claim it before touching the
    // filesystem, or let cancellation withdraw it without waiting for a free slot.
    let claimed = Arc::new(AtomicBool::new(false));
    let worker = claimed.clone();
    let mut prepare = tokio::task::spawn_blocking(move || -> Result<_, GrabError> {
        if worker.swap(true, Ordering::AcqRel) {
            return Err(GrabError::Cancelled);
        }
        let check = || {
            check_cancel(&signal)?;
            if Instant::now() >= deadline {
                return Err(GrabError::ErrNoImage);
            }
            Ok(())
        };
        check()?;
        let dir = output_directory(&options)?;
        check()?;
        collect_stale(&dir, SystemTime::now(), check)?;
        check()?;
        Ok(allocate(&dir, output)?)
    });
    struct WithdrawOnDrop {
        claimed: Arc<AtomicBool>,
        abort: tokio::task::AbortHandle,
        armed: bool,
    }
    impl Drop for WithdrawOnDrop {
        fn drop(&mut self) {
            if self.armed && !self.claimed.swap(true, Ordering::AcqRel) {
                self.abort.abort();
            }
        }
    }
    let mut withdraw = WithdrawOnDrop {
        claimed: claimed.clone(),
        abort: prepare.abort_handle(),
        armed: true,
    };
    let prepared = tokio::select! {
        biased;
        () = ctx.cancelled() => Err(GrabError::Cancelled),
        () = tokio::time::sleep_until(deadline) => Err(GrabError::ErrNoImage),
        result = &mut prepare => Ok(result.map_err(io::Error::other)??),
    };
    withdraw.armed = false;
    let (path, file) = match prepared {
        Ok(pair) => pair,
        Err(reason) => {
            if claimed.swap(true, Ordering::AcqRel) {
                // Already running: join before returning so its path guard is dropped.
                let _ = prepare.await;
            } else {
                prepare.abort();
            }
            return Err(reason);
        }
    };
    let commands = commands
        .iter()
        .map(|(argv, output)| image_command(argv, *output, &path.0, file.as_ref()))
        .collect::<io::Result<Vec<_>>>()?;
    drop(file);
    execute_candidates(commands, |command| run(command, ctx, deadline, false)).await?;
    let meta = tokio::select! {
        biased;
        () = ctx.cancelled() => return Err(GrabError::Cancelled),
        () = tokio::time::sleep_until(deadline) => return Err(GrabError::ErrNoImage),
        result = tokio::fs::symlink_metadata(&path.0) => result.map_err(|_| GrabError::ErrNoImage)?,
    };
    check_cancel(ctx)?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return Err(GrabError::ErrNoImage);
    }
    Ok(path.keep())
}

fn image_command<S: AsRef<std::ffi::OsStr>>(
    argv: &[S],
    output: ImageOutput,
    path: &Path,
    file: Option<&File>,
) -> io::Result<Command> {
    let mut command = command_from_argv(argv);
    match output {
        ImageOutput::Argument => {
            command.arg(path);
        }
        ImageOutput::Environment(key) => {
            command.env(key, path);
        }
        ImageOutput::Stdout => {
            let file = file.ok_or_else(|| io::Error::other("missing clipboard output file"))?;
            command.stdout(Stdio::from(file.try_clone()?));
        }
    }
    Ok(command)
}

pub async fn read_clipboard_text(ctx: &CancelSignal) -> Result<String, GrabError> {
    let commands = text_commands_for(std::env::consts::OS)
        .iter()
        .map(|argv| command_from_argv(argv))
        .collect();
    read_text_commands(ctx, commands).await
}

/// Read text using an explicit command argv. The command's stdout is decoded as UTF-8.
pub async fn read_clipboard_text_with(
    ctx: &CancelSignal,
    argv: Vec<OsString>,
) -> Result<String, GrabError> {
    let commands = if argv.is_empty() {
        Vec::new()
    } else {
        vec![command_from_argv(&argv)]
    };
    read_text_commands(ctx, commands).await
}

async fn read_text_commands(
    ctx: &CancelSignal,
    commands: Vec<Command>,
) -> Result<String, GrabError> {
    check_cancel(ctx)?;
    let deadline = Instant::now() + BUDGET;
    let bytes = execute_candidates(commands, |command| run(command, ctx, deadline, true)).await?;
    String::from_utf8(bytes)
        .map_err(|err| GrabError::Io(io::Error::new(io::ErrorKind::InvalidData, err)))
}

fn command_from_argv<S: AsRef<std::ffi::OsStr>>(argv: &[S]) -> Command {
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

enum Attempt {
    Missing,
    Done(Result<Vec<u8>, GrabError>),
}

async fn execute_candidates<F: Future<Output = Attempt>>(
    commands: Vec<Command>,
    mut execute: impl FnMut(Command) -> F,
) -> Result<Vec<u8>, GrabError> {
    if commands.is_empty() {
        return Err(GrabError::ErrNoGrabber);
    }
    for command in commands {
        if let Attempt::Done(result) = execute(command).await {
            return result;
        }
    }
    Err(GrabError::ErrNoImage)
}

async fn run(
    mut command: Command,
    ctx: &CancelSignal,
    deadline: Instant,
    capture: bool,
) -> Attempt {
    if let Err(err) = check_cancel(ctx) {
        return Attempt::Done(Err(err));
    }
    if Instant::now() >= deadline {
        return Attempt::Done(Err(GrabError::ErrNoImage));
    }
    if capture {
        command.stdout(Stdio::piped());
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Attempt::Missing,
        Err(_) => return Attempt::Done(Err(GrabError::ErrNoImage)),
    };
    // Own the pipes inside the selected future so dropping it closes them before reaping.
    let stdout = child.stdout.take();
    let mut stderr = child.stderr.take().expect("stderr configured as a pipe");
    let drain_and_wait = async {
        let read_stdout = async move {
            let mut bytes = Vec::new();
            if let Some(mut stdout) = stdout {
                stdout.read_to_end(&mut bytes).await?;
            }
            Ok::<_, io::Error>(bytes)
        };
        let read_stderr = async move { tokio::io::copy(&mut stderr, &mut sink()).await };
        tokio::try_join!(child.wait(), read_stdout, read_stderr)
    };
    let result = tokio::select! {
        biased;
        () = ctx.cancelled() => Err(GrabError::Cancelled),
        () = tokio::time::sleep_until(deadline) => Err(GrabError::ErrNoImage),
        result = drain_and_wait => match result {
            Ok((status, bytes, _)) if status.success() => Ok(bytes),
            _ => Err(GrabError::ErrNoImage),
        }
    };
    if result.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    Attempt::Done(result)
}

fn output_directory(options: &GrabOptions) -> Result<PathBuf, GrabError> {
    if !options.no_save && !options.cache_dir.as_os_str().is_empty() {
        let root = std::path::absolute(&options.cache_dir)?;
        let dir = root.join("clipboard");
        // GC may remove stale captures. Never follow a redirected cache leaf.
        if secure_leaf(&root, &dir).is_ok() {
            return Ok(dir);
        }
    }
    let root = options.temp_root.clone().unwrap_or_else(std::env::temp_dir);
    let root = canonical_missing(&root)?;
    let dir = root.join(TEMP_LEAF);
    let candidate = canonical_missing(&dir)?;
    for protected in &options.protected_dirs {
        let protected = canonical_missing(protected)?;
        if contains(&candidate, &protected) || contains(&protected, &candidate) {
            return Err(GrabError::ErrNoImage);
        }
    }
    secure_leaf(&root, &dir)?;
    Ok(dir)
}

pub(crate) fn canonical_missing(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut ancestor = absolute.as_path();
    let mut suffix = Vec::new();
    let mut resolved = loop {
        match canonical_project_root(ancestor) {
            Ok(path) => break path,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // A broken link has an unknown physical target. Fail closed.
                match fs::symlink_metadata(ancestor) {
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                    Ok(_) => return Err(err),
                }
                let Some(parent) = ancestor.parent() else {
                    return Err(err);
                };
                suffix.push(ancestor.components().next_back().expect("path has parent"));
                ancestor = parent;
            }
            Err(err) => return Err(err),
        }
    };
    for component in suffix.into_iter().rev() {
        if component == Component::ParentDir {
            resolved.pop();
        } else {
            resolved.push(component.as_os_str());
        }
    }
    Ok(resolved)
}

pub(crate) fn contains(path: &Path, prefix: &Path) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let mut path = path.components();
        prefix
            .components()
            .all(|part| path.next().is_some_and(|next| component_eq(next, part)))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    path.starts_with(prefix)
}

// Canonicalization cannot resolve case aliases of missing components. Conservatively
// protect both spellings on macOS, including on case-sensitive volumes.
#[cfg(target_os = "macos")]
fn component_eq(a: Component<'_>, b: Component<'_>) -> bool {
    arbitrate_core::pathop::equal_fold_simple(
        &a.as_os_str().to_string_lossy(),
        &b.as_os_str().to_string_lossy(),
    )
}

#[cfg(windows)]
fn component_eq(a: Component<'_>, b: Component<'_>) -> bool {
    use arbitrate_core::pathop::equal_fold_simple;
    use std::ffi::OsStr;
    use std::path::Prefix;

    let eq = |a: &OsStr, b: &OsStr| equal_fold_simple(&a.to_string_lossy(), &b.to_string_lossy());
    if let (Component::Prefix(a), Component::Prefix(b)) = (a, b) {
        match (a.kind(), b.kind()) {
            (
                Prefix::Disk(a) | Prefix::VerbatimDisk(a),
                Prefix::Disk(b) | Prefix::VerbatimDisk(b),
            ) => {
                return a.eq_ignore_ascii_case(&b);
            }
            (
                Prefix::UNC(server_a, share_a) | Prefix::VerbatimUNC(server_a, share_a),
                Prefix::UNC(server_b, share_b) | Prefix::VerbatimUNC(server_b, share_b),
            ) => {
                return eq(server_a, server_b) && eq(share_a, share_b);
            }
            _ => {}
        }
        return eq(a.as_os_str(), b.as_os_str());
    }
    eq(a.as_os_str(), b.as_os_str())
}

fn secure_leaf(root: &Path, dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(root)?;
            #[cfg(unix)]
            let created = {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new().mode(0o700).create(dir)
            };
            #[cfg(not(unix))]
            let created = fs::create_dir(dir);
            match created {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
        Err(err) => return Err(err),
    }
    let meta = fs::symlink_metadata(dir)?;
    #[cfg(windows)]
    let reparse = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let reparse = false;
    if !meta.file_type().is_dir() || reparse {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "clipboard path is not a plain directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "clipboard directory is not private",
            ));
        }
    }
    Ok(())
}

fn collect_stale(
    dir: &Path,
    now: SystemTime,
    check: impl Fn() -> Result<(), GrabError>,
) -> Result<(), GrabError> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        check()?;
        let name = entry.file_name();
        let bytes = name.as_encoded_bytes();
        if !bytes.starts_with(b"clip-") || !bytes.ends_with(b".png") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_file()
            && meta
                .modified()
                .is_ok_and(|modified| now.duration_since(modified).is_ok_and(|age| age > MAX_AGE))
        {
            check()?;
            let _ = fs::remove_file(path);
        }
    }
    Ok(())
}

struct OutputPath(PathBuf);

impl OutputPath {
    fn keep(mut self) -> PathBuf {
        std::mem::take(&mut self.0)
    }
}

impl Drop for OutputPath {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() && fs::remove_file(&self.0).is_err() {
            let _ = fs::remove_dir(&self.0);
        }
    }
}

fn allocate(dir: &Path, output: ImageOutput) -> io::Result<(OutputPath, Option<File>)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let timestamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    loop {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            "clip-{}-{timestamp:x}-{seq:x}.png",
            std::process::id()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = match options.open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        };
        let path = OutputPath(path);
        if output == ImageOutput::Stdout {
            return Ok((path, Some(file)));
        }
        drop(file);
        fs::remove_file(&path.0)?;
        return Ok((path, None));
    }
}

#[cfg(test)]
#[path = "../tests/fixtures/test_dir.rs"]
mod test_dir;

#[cfg(test)]
mod tests {
    use super::test_dir::TestDir;
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn platform_commands_keep_output_paths_out_of_scripts() {
        let path = Path::new(r"C:\Users\张 O'Brien\clip-a.png");
        let windows = default_grab_command_for("windows")[0];
        assert_eq!(
            &windows.argv[..5],
            &[
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command"
            ]
        );
        assert!(windows.argv[5].contains("Clipboard]::GetImage()"));
        assert!(windows.argv[5].contains("$env:SEEK_CLIPIMAGE_OUT"));
        let command = image_command(windows.argv, windows.output, path, None).unwrap();
        let command = command.as_std();
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            &windows.argv[1..].iter().map(OsStr::new).collect::<Vec<_>>()[..]
        );
        assert_eq!(
            command.get_envs().collect::<Vec<_>>(),
            vec![(OsStr::new(WINDOWS_OUTPUT), Some(path.as_os_str()))]
        );

        let mac = default_grab_command_for("macos")[0];
        assert_eq!(&mac.argv[..2], &["osascript", "-e"]);
        assert!(mac.argv[2].contains("PNGf"));
        let command = image_command(mac.argv, mac.output, path, None).unwrap();
        assert_eq!(command.as_std().get_args().last(), Some(path.as_os_str()));
        assert_eq!(command.as_std().get_envs().count(), 0);

        let linux = default_grab_command_for("linux");
        assert_eq!(linux[0].argv, &["wl-paste", "--type", "image/png"]);
        assert_eq!(
            linux[1].argv,
            &["xclip", "-selection", "clipboard", "-t", "image/png", "-o"]
        );
        assert!(linux.iter().all(|cmd| cmd.output == ImageOutput::Stdout));
        assert!(default_grab_command_for("unknown").is_empty());
    }

    #[test]
    fn text_platform_commands_preserve_native_content() {
        assert_eq!(text_commands_for("macos"), &[&["pbpaste"]]);
        assert_eq!(text_commands_for("linux")[0], &["wl-paste", "--no-newline"]);
        assert_eq!(
            text_commands_for("linux")[1],
            &["xclip", "-selection", "clipboard", "-o"]
        );
        let windows = text_commands_for("windows")[0];
        assert_eq!(
            &windows[..5],
            &[
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command"
            ]
        );
        assert!(windows[5].contains("[System.Text.UTF8Encoding]::new($false)"));
        assert!(
            windows[5]
                .contains("$t = Get-Clipboard -Raw; if ($null -ne $t) { [Console]::Write($t) }")
        );
    }

    #[test]
    fn host_override_splits_only_on_whitespace() {
        let paths = Paths::from_root("home");
        let project = Path::new("project");
        let options = GrabOptions::for_host(
            &paths,
            Some(Path::new("sessions")),
            project,
            true,
            Some("  custom 'two words'\t"),
        );
        assert_eq!(options.command, ["custom", "'two", "words'"]);
        assert_eq!(options.cache_dir, paths.cache());
        assert_eq!(
            options.protected_dirs,
            [
                paths.root().to_owned(),
                PathBuf::from("sessions"),
                project.join(ROOT_DIR_NAME)
            ]
        );
        assert!(options.no_save);
        assert!(
            GrabOptions::for_host(&paths, None, project, false, Some("  "))
                .command
                .is_empty()
        );
    }

    #[tokio::test]
    async fn linux_fallback_only_on_missing_executable() {
        for missing in [true, false] {
            let commands = default_grab_command_for("linux")
                .iter()
                .map(|spec| command_from_argv(spec.argv))
                .collect();
            let mut attempts = Vec::new();
            let result = execute_candidates(commands, |command| {
                let program = command.as_std().get_program();
                attempts.push(program.to_owned());
                let result = if program == "xclip" {
                    Attempt::Done(Ok(b"image".to_vec()))
                } else if missing {
                    Attempt::Missing
                } else {
                    Attempt::Done(Err(GrabError::ErrNoImage))
                };
                std::future::ready(result)
            })
            .await;
            if missing {
                assert_eq!(attempts, ["wl-paste", "xclip"]);
                assert_eq!(result.unwrap(), b"image");
            } else {
                assert_eq!(attempts, ["wl-paste"]);
                assert!(matches!(result, Err(GrabError::ErrNoImage)));
            }
        }
        assert!(matches!(
            execute_candidates(Vec::new(), |_| std::future::ready(Attempt::Missing)).await,
            Err(GrabError::ErrNoGrabber)
        ));
        assert!(matches!(
            execute_candidates(
                vec![Command::new("wl-paste"), Command::new("xclip")],
                |_| std::future::ready(Attempt::Missing)
            )
            .await,
            Err(GrabError::ErrNoImage)
        ));
    }

    #[test]
    fn stale_cleanup_only_removes_matching_regular_files_older_than_a_day() {
        let root = TestDir::new();
        let old = SystemTime::now() - MAX_AGE - Duration::from_secs(120);
        for (name, modified) in [
            ("clip-old.png", old),
            ("clip-edge.png", old + Duration::from_secs(60)),
            ("clip-new.png", old + Duration::from_secs(120)),
            ("other.png", old),
        ] {
            let file = File::create(root.0.join(name)).unwrap();
            file.set_modified(modified).unwrap();
        }
        fs::create_dir(root.0.join("clip-dir.png")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.0.join("other.png"), root.0.join("clip-link.png")).unwrap();
        let edge = fs::metadata(root.0.join("clip-edge.png"))
            .unwrap()
            .modified()
            .unwrap();
        assert!(matches!(
            collect_stale(&root.0, edge + MAX_AGE, || Err(GrabError::Cancelled)),
            Err(GrabError::Cancelled)
        ));
        assert!(root.0.join("clip-old.png").exists());
        collect_stale(&root.0, edge + MAX_AGE, || Ok(())).unwrap();
        assert!(!root.0.join("clip-old.png").exists());
        for name in ["clip-edge.png", "clip-new.png", "other.png", "clip-dir.png"] {
            assert!(root.0.join(name).exists());
        }
        #[cfg(unix)]
        assert!(
            fs::symlink_metadata(root.0.join("clip-link.png"))
                .unwrap()
                .is_symlink()
        );
    }

    #[cfg(windows)]
    #[test]
    fn protected_prefix_folds_case_across_windows_path_spellings() {
        assert!(contains(
            Path::new(r"\\?\C:\Users\TEST\files"),
            Path::new(r"c:\users\test")
        ));
        assert!(contains(
            Path::new(r"\\?\UNC\SERVER\Share\files"),
            Path::new(r"\\server\share")
        ));
        assert!(!contains(
            Path::new(r"C:\Users\TESTING\files"),
            Path::new(r"C:\Users\TEST")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn temporary_directory_rejects_public_permissions_and_symlink_leaf() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = TestDir::new();
        let leaf = root.0.join(TEMP_LEAF);
        fs::create_dir(&leaf).unwrap();
        fs::set_permissions(&leaf, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            secure_leaf(&root.0, &leaf).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        fs::remove_dir(&leaf).unwrap();
        symlink(&root.0, &leaf).unwrap();
        assert_eq!(
            secure_leaf(&root.0, &leaf).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[cfg(unix)]
    #[test]
    fn temporary_overlap_resolves_existing_ancestor_symlinks() {
        use std::os::unix::fs::symlink;
        let root = TestDir::new();
        let real = root.0.join("real");
        let alias = root.0.join("alias");
        fs::create_dir(&real).unwrap();
        symlink(&real, &alias).unwrap();
        let mut options = GrabOptions {
            no_save: true,
            temp_root: Some(alias.join("missing").join("..").join("temp")),
            protected_dirs: vec![real.join("temp")],
            ..GrabOptions::default()
        };
        assert!(matches!(
            output_directory(&options),
            Err(GrabError::ErrNoImage)
        ));
        assert_eq!(fs::read_dir(&real).unwrap().count(), 0);

        options.temp_root = Some(alias);
        options.protected_dirs = vec![real.join("other")];
        assert!(output_directory(&options).unwrap().is_dir());
    }
}
