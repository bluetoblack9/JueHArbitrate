#![allow(dead_code)]
pub mod mock_http;

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Keep the native process and network environment available to Windows
/// without inheriting credentials, provider overrides or proxy settings.
pub fn isolated_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command
        .env_clear()
        .env("NO_PROXY", "127.0.0.1,localhost,::1");
    for name in [
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "PATH",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

pub struct TempRoot {
    pub path: PathBuf,
}

impl TempRoot {
    pub fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("arbitrate-test-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        TempRoot { path }
    }
    pub fn user_root(&self) -> PathBuf {
        let p = self.path.join("user");
        std::fs::create_dir_all(&p).unwrap();
        p
    }
    pub fn project(&self, name: &str) -> PathBuf {
        let p = self.path.join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    }
    pub fn seek_home_env(&self) -> (String, String) {
        (
            "SEEK_HOME".into(),
            self.user_root().to_string_lossy().into_owned(),
        )
    }

    pub fn project_canonical(&self, name: &str) -> PathBuf {
        let p = self.project(name);
        arbitrate_core::paths::canonical_project_root(&p).unwrap()
    }

    /// 仅返回尚未创建的 `SEEK_HOME` 路径，不触碰磁盘；
    /// 供 `--no-save` 场景验证不会静默创建用户数据根及其子目录/缓存文件。
    pub fn seek_home_uncreated_env(&self) -> (String, String) {
        let p = self.path.join("user-uncreated");
        ("SEEK_HOME".into(), p.to_string_lossy().into_owned())
    }

    /// 仅返回尚未创建的 `SEEK_SESSIONS_DIR` override 路径，不触碰磁盘；
    /// 供 `--no-save` 场景验证不会静默创建会话目录。
    pub fn seek_sessions_dir_uncreated_env(&self) -> (String, String) {
        let p = self.path.join("sessions-override-uncreated");
        ("SEEK_SESSIONS_DIR".into(), p.to_string_lossy().into_owned())
    }

    /// 预创建已存在的 `SEEK_SESSIONS_DIR` override 目录并返回环境变量键值对；
    /// 供需要预置已有会话文件或持久化写入的测试使用。
    pub fn seek_sessions_dir_env(&self) -> (String, String) {
        let p = self.path.join("sessions-override");
        std::fs::create_dir_all(&p).unwrap();
        ("SEEK_SESSIONS_DIR".into(), p.to_string_lossy().into_owned())
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub struct FixedClock {
    pub epoch_secs: i64,
}
impl FixedClock {
    pub fn now(&self) -> i64 {
        self.epoch_secs
    }
    pub fn advance(&mut self, secs: i64) {
        self.epoch_secs += secs;
    }
}

pub fn fixed_id(prefix: &str, n: u32) -> String {
    format!("{prefix}-{n:06}")
}

pub fn load_fixture(rel: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel);
    std::fs::read_to_string(p).unwrap()
}

#[derive(Clone, Debug)]
pub struct StubOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone, Debug)]
pub struct StubCall {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

pub trait CommandRunner {
    fn run(&mut self, program: &str, args: &[String], env: &[(String, String)]) -> StubOutput;
}

pub struct RecordingRunner {
    pub calls: Vec<StubCall>,
    canned: StubOutput,
}
impl RecordingRunner {
    pub fn new(canned: StubOutput) -> Self {
        RecordingRunner {
            calls: Vec::new(),
            canned,
        }
    }
}
impl CommandRunner for RecordingRunner {
    fn run(&mut self, program: &str, args: &[String], env: &[(String, String)]) -> StubOutput {
        self.calls.push(StubCall {
            program: program.into(),
            args: args.to_vec(),
            env: env.to_vec(),
        });
        self.canned.clone()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FsEntry {
    Dir,
    File(Vec<u8>),
    Symlink(PathBuf),
}

/// 递归捕获根目录存在性及目录下全部空目录、常规文件原始字节与符号链接目标。
/// `None` 表示根目录不存在；`Some(map)` 表示根目录存在（空目录为 `Some({})`）。
/// 除根目录 `NotFound` 外，任何目录枚举、元数据或读文件错误均直接 panic 使测试失败。
pub fn snapshot_tree(root: &Path) -> Option<BTreeMap<PathBuf, FsEntry>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, FsEntry>) {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap_or_else(|e| panic!("snapshot_tree read_dir {}: {e}", dir.display()))
            .map(|entry| {
                entry
                    .unwrap_or_else(|e| panic!("snapshot_tree entry in {}: {e}", dir.display()))
                    .path()
            })
            .collect();
        paths.sort();
        for path in paths {
            let meta = std::fs::symlink_metadata(&path)
                .unwrap_or_else(|e| panic!("snapshot_tree metadata {}: {e}", path.display()));
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            let ft = meta.file_type();
            if ft.is_symlink() {
                let target = std::fs::read_link(&path)
                    .unwrap_or_else(|e| panic!("snapshot_tree read_link {}: {e}", path.display()));
                out.insert(rel, FsEntry::Symlink(target));
            } else if ft.is_dir() {
                out.insert(rel, FsEntry::Dir);
                walk(base, &path, out);
            } else if ft.is_file() {
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|e| panic!("snapshot_tree read {}: {e}", path.display()));
                out.insert(rel, FsEntry::File(bytes));
            } else {
                panic!("snapshot_tree unexpected file type at {}", path.display());
            }
        }
    }
    let meta = match std::fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => panic!("snapshot_tree root metadata {}: {e}", root.display()),
    };
    let mut out = BTreeMap::new();
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = std::fs::read_link(root)
            .unwrap_or_else(|e| panic!("snapshot_tree read_link {}: {e}", root.display()));
        out.insert(PathBuf::from("."), FsEntry::Symlink(target));
    } else if ft.is_dir() {
        walk(root, root, &mut out);
    } else if ft.is_file() {
        let bytes = std::fs::read(root)
            .unwrap_or_else(|e| panic!("snapshot_tree read {}: {e}", root.display()));
        out.insert(PathBuf::from("."), FsEntry::File(bytes));
    } else {
        panic!("snapshot_tree unexpected root type at {}", root.display());
    }
    Some(out)
}

pub struct ScriptedRunner {
    calls: Vec<StubCall>,
    queue: VecDeque<StubOutput>,
    fallback: StubOutput,
}

impl ScriptedRunner {
    pub fn new(outputs: Vec<StubOutput>, fallback: StubOutput) -> Self {
        Self {
            calls: Vec::new(),
            queue: outputs.into(),
            fallback,
        }
    }

    pub fn calls(&self) -> &[StubCall] {
        &self.calls
    }

    pub fn call_count(&self) -> usize {
        self.calls.len()
    }

    pub fn assert_zero_calls(&self) {
        assert!(
            self.calls.is_empty(),
            "expected zero command invocations, got {:?}",
            self.calls
        );
    }
}

impl CommandRunner for ScriptedRunner {
    fn run(&mut self, program: &str, args: &[String], env: &[(String, String)]) -> StubOutput {
        self.calls.push(StubCall {
            program: program.into(),
            args: args.to_vec(),
            env: env.to_vec(),
        });
        self.queue
            .pop_front()
            .unwrap_or_else(|| self.fallback.clone())
    }
}
