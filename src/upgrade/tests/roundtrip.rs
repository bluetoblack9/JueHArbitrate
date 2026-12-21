//! Build two genuine CLI versions in an isolated workspace and replace only its installed copy.
use super::{CancelSource, Fault, fixture, mock_release};
use crate::cli::{
    args::Flags,
    upgrade::{Request, run_with_io},
};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

fn copy_tree(from: &Path, to: &Path, all_files: bool) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        let path = entry.path();
        let dest = to.join(entry.file_name());
        if kind.is_dir() {
            if !matches!(
                entry.file_name().to_str(),
                Some("target" | ".git" | ".arbitrate")
            ) {
                copy_tree(&path, &dest, all_files)
            }
        } else if kind.is_file()
            && (all_files
                || entry.file_name() == "Cargo.toml"
                || matches!(
                    path.extension().and_then(|e| e.to_str()),
                    Some("rs" | "md" | "html")
                ))
        {
            fs::copy(path, dest).unwrap();
        }
    }
}
fn build(root: &Path) -> PathBuf {
    let target = root.join("target");
    let out = Command::new(env!("CARGO"))
        .current_dir(root)
        .args(["build", "--locked", "--offline", "--bin", "arbitrate"])
        .env("CARGO_TARGET_DIR", &target)
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env_remove("CARGO_BUILD_TARGET")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "isolated build failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    target
        .join("debug")
        .join(format!("arbitrate{}", env::consts::EXE_SUFFIX))
}
fn prepare(root: &Path) -> (PathBuf, Vec<u8>) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"));
    let work = root.join("build");
    fs::create_dir(&work).unwrap();
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "RELEASE-CHANNEL.json",
        "rust-toolchain.toml",
    ] {
        fs::copy(source.join(name), work.join(name)).unwrap();
    }
    for (name, all_files) in [("crates", false), ("src", false), ("assets", true)] {
        copy_tree(&source.join(name), &work.join(name), all_files)
    }
    let first = build(&work);
    let installed = root.join(first.file_name().unwrap());
    fs::copy(&first, &installed).unwrap();
    for (name, from, to) in [
        (
            "Cargo.toml",
            "version.workspace = true",
            "version = \"1.2.3\"",
        ),
        (
            "Cargo.lock",
            "name = \"arbitrate\"\nversion = \"0.1.0\"",
            "name = \"arbitrate\"\nversion = \"1.2.3\"",
        ),
    ] {
        let path = work.join(name);
        let text = fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        assert_eq!(text.matches(from).count(), 1);
        fs::write(path, text.replace(from, to)).unwrap();
    }
    let next = fs::read(build(&work)).unwrap();
    assert!(next.len() <= 128 * 1024 * 1024);
    (installed, next)
}

fn isolated(path: &Path) -> Command {
    let root = path.parent().unwrap();
    let mut cmd = Command::new(path);
    cmd.current_dir(root)
        .env_clear()
        .env("SEEK_HOME", root.join("data"))
        .env("NO_PROXY", "127.0.0.1,localhost,::1")
        .stdin(Stdio::null());
    for key in [
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "TEMP",
        "TMP",
        "TMPDIR",
        "PATH",
    ] {
        if let Some(v) = env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd
}
fn version(path: &Path, want: &str) {
    let out = isolated(path).arg("-version").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), want);
    eprintln!("{} -version → {want}", path.display());
}

// Hold the old executable inside a real, in-flight provider request during replacement.
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Running {
    fn start(path: &Path) -> (Self, TcpStream) {
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        tcp.set_nonblocking(true).unwrap();
        let mut child = Self(
            isolated(path)
                .args([
                    "-provider",
                    "compatible",
                    "-base-url",
                    &format!("http://{}/chat", tcp.local_addr().unwrap()),
                    "-model",
                    "local",
                    "-no-save",
                    "-p",
                    "ping",
                ])
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        let socket = loop {
            match tcp.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        child.0.try_wait().unwrap().is_none(),
                        "old CLI exited before request"
                    );
                    assert!(Instant::now() < deadline, "no model request");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("{e}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(&socket);
        let mut size = 0;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                size = n.trim().parse().unwrap()
            }
        }
        let mut body = vec![0; size];
        reader.read_exact(&mut body).unwrap();
        assert!(String::from_utf8_lossy(&body).contains("ping"));
        (child, socket)
    }
    fn finish(mut self, mut socket: TcpStream) {
        assert!(self.0.try_wait().unwrap().is_none());
        eprintln!(
            "PID {} still running before releasing the response",
            self.0.id()
        );
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"pong\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        socket.flush().unwrap();
        let _ = socket.shutdown(Shutdown::Write);
        drop(socket);
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success());
                eprintln!("PID {} exited successfully", self.0.id());
                break;
            }
            assert!(Instant::now() < deadline, "CLI failed to stop");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
pub(super) async fn verify() {
    use sha2::{Digest, Sha256};

    let tmp = tempfile::tempdir().unwrap();
    let root = arbitrate_core::paths::canonical_project_root(tmp.path()).unwrap();
    let (target, new) = prepare(&root);
    assert_eq!(
        arbitrate_core::paths::canonical_project_root(&target)
            .unwrap()
            .parent(),
        Some(root.as_path())
    );
    version(&target, "arbitrate 0.1.0");
    let old = fs::read(&target).unwrap();
    eprintln!("Before upgrade SHA-256 {:x}", Sha256::digest(&old));

    // Failure injection must preserve the runnable old binary untouched.
    {
        let (_bad_server, mut bad_service) =
            fixture(env::consts::OS, env::consts::ARCH, &new, Fault::Hash);
        bad_service.target = Some(target.clone());
        let request = Request::from_flags(&Flags::parse(&["-upgrade".into()]).unwrap()).unwrap();
        let mut err = vec![];
        let code = run_with_io(
            request,
            "0.1.0",
            &bad_service,
            CancelSource::new().1,
            &mut vec![],
            &mut err,
        )
        .await;
        assert_ne!(code, 0, "corrupted checksum must fail");
        assert!(fs::read(&target).unwrap() == old);
        version(&target, "arbitrate 0.1.0");
    }

    let (_server, mut service) = mock_release(env::consts::OS, env::consts::ARCH, &new);
    service.target = Some(target.clone());
    for flag in ["-upgrade-dry-run", "-upgrade"] {
        let request = Request::from_flags(&Flags::parse(&[flag.into()]).unwrap()).unwrap();
        let running = (flag == "-upgrade").then(|| Running::start(&target));
        let mut err = vec![];
        let code = run_with_io(
            request,
            "0.1.0",
            &service,
            CancelSource::new().1,
            &mut vec![],
            &mut err,
        )
        .await;
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
        let installed = fs::read(&target).unwrap();
        eprintln!(
            "{flag} exited {code}, SHA-256 {:x}",
            Sha256::digest(&installed)
        );
        if let Some((child, socket)) = running {
            assert!(installed == new);
            child.finish(socket);
        } else {
            assert!(installed == old)
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&target).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "upgraded binary must remain executable");
        assert!(!root.join("arbitrate.old").exists());
    }
    version(&target, "arbitrate 1.2.3");
    let backup = root.join("arbitrate.exe.old");
    if cfg!(windows) {
        assert!(fs::read(&backup).unwrap() == old);
        eprintln!("arbitrate.exe.old matches the original after -version");
    }
    let unrelated = root.join("unrelated.exe.old");
    fs::write(&unrelated, b"keep-me").unwrap();
    let (child, socket) = Running::start(&target);
    child.finish(socket);
    assert!(!backup.exists());
    assert!(
        unrelated.exists(),
        "startup cleanup must remove only its own .old"
    );
    eprintln!("Normal restart verified, no matching backup remains, unrelated.exe.old retained");
}
