use super::*;

#[test]
fn channel_and_versions() {
    assert_eq!(Channel::embedded().unwrap_err(), UpgradeError::Unconfigured);
    assert!(matches!(
        Channel::new("WHYiyhw", "Seek"),
        Err(UpgradeError::ForbiddenChannel(_))
    ));
    for (current, tag, expected) in [
        ("arbitrate 0.1.0", "v0.1.0", false),
        ("v0.9.0 · ab+", "0.10.0", true),
        ("1.0.0-rc.1", "v1.0.0-rc.2", true),
        ("1.0.0-rc.10", "v1.0.0-rc.2", true),
        ("1.0.0-rc.2", "v1.0.0", true),
        ("v1.0.0+debug", "1.0.0+release", false),
        ("1.0.0+release", "v1.0.0+debug", false),
        ("2.0.0", "1.9.9", false),
    ] {
        assert_eq!(version::newer(current, tag), Ok(expected));
    }
    for s in [
        "",
        "v1.0",
        "v1.2.3 · hash",
        "v1.02.3",
        "v1.0.0-extra..id",
        "1.0.0-01",
        "vv1.0.0",
    ] {
        assert!(version::parse_tag(s).is_err(), "{s}");
    }
    for s in ["", "dev · abc", "(devel)", "unknown", "v0.0.0-20210101"] {
        assert!(version::is_dev(s, true));
        assert_eq!(version::newer(s, "1.0.0"), Ok(true));
    }
    assert!(version::is_dev("0.1.0", false));
    assert!(!version::is_dev("0.1.0", true));
}

use arbitrate_tools::cancel::CancelSource;

#[tokio::test]
async fn dropped_install_future_cannot_replace_target_later() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("app");
    std::fs::write(&target, b"original").unwrap();
    let path = target.clone();
    let mut candidate = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    candidate.write_all(b"new").unwrap();
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let (finished, done) = tokio::sync::oneshot::channel();
    let mut pending = Box::pin(install_worker(CancelSource::new().1, move |cancel| {
        started.send(()).unwrap();
        wait.recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        finished
            .send(replace::install(candidate, &path, &cancel))
            .unwrap();
        Ok(3)
    }));
    tokio::select! {
        result = &mut pending => panic!("installation unexpectedly finished: {result:?}"),
        result = ready => result.unwrap(),
    }
    drop(pending);
    release.send(()).unwrap();
    assert_eq!(done.await.unwrap(), Err(UpgradeError::Cancelled));
    assert_eq!(std::fs::read(target).unwrap(), b"original");
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[tokio::test]
async fn cache_replay_and_throttle() {
    let dir = tempfile::tempdir().unwrap();
    let cache = CheckCache::new(Some(dir.path().to_owned()), "demo", "app", false);
    let cancel = CancelSource::new().1;
    assert_eq!(
        cache
            .probe_with("1.0.0", false, cancel.clone(), || async {
                Ok(Some(ReleaseInfo {
                    tag: "v2.0.0".into(),
                    version: "2.0.0".into(),
                    notes: String::new(),
                }))
            })
            .await
            .as_deref(),
        Some("v2.0.0")
    );
    for (current, tag) in [("1.0.0", Some("v2.0.0")), ("2.0.0", None)] {
        assert_eq!(
            cache
                .probe_with(current, false, cancel.clone(), || async { panic!("fresh") })
                .await
                .as_deref(),
            tag
        );
    }
    let other = CheckCache::new(Some(dir.path().to_owned()), "demo", "another", false);
    assert!(other.load().is_none());
    assert_eq!(
        other
            .probe_with("1.0.0", false, cancel.clone(), || async {
                Err(UpgradeError::Network("offline".into()))
            })
            .await,
        None
    );
    assert_eq!(other.load().unwrap().latest_tag, "");
    // Fresh empty-tag negative cache suppresses subsequent probes within 24h.
    assert_eq!(
        other
            .probe_with("1.0.0", false, cancel, || async {
                panic!("throttled negative cache must not probe again")
            })
            .await,
        None
    );
}

#[test]
fn checksum_entries_require_exact_names() {
    let digest = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
    assert_eq!(
        checksum::expected(&format!(" # comment\n{digest} *bin\n"), "bin").unwrap(),
        digest.to_lowercase()
    );
    for s in [
        format!("{digest} ./bin"),
        format!("{digest} bin.extra"),
        format!("{digest} a bin"),
        "x".repeat(1048577),
        format!("{} bin", "z".repeat(64)),
        format!("{digest} bin\n{} bin", "0".repeat(64)),
    ] {
        assert!(checksum::expected(&s, "bin").is_err());
    }
}

#[test]
fn github_tokens_and_asset_paths() {
    assert_eq!(
        github::token(Some(" test "), Some("b")).as_deref(),
        Some("test")
    );
    assert_eq!(github::token(Some(" "), Some(" b ")).as_deref(), Some("b"));
    assert_eq!(github::token(None, None), None);
    let c = Channel::new("demo", "app").unwrap();
    let client = github::Github::default();
    for (url, ok) in [
        (
            "https://github.com/demo/app/releases/download/v1.2.3%2Babc/name",
            true,
        ),
        (
            "https://evil.com/demo/app/releases/download/v1.2.3+abc/name",
            false,
        ),
        (
            "https://github.com/demo/x/../app/releases/download/v1.2.3+abc/name",
            false,
        ),
        (
            "https://github.com/demo/x/%2e%2e/app/releases/download/v1.2.3+abc/name",
            false,
        ),
        (
            "https://github.com/demo/app/releases/download/v1.2.3+abc/other",
            false,
        ),
        (
            "https://token@github.com/demo/app/releases/download/v1.2.3+abc/name",
            false,
        ),
        (
            "https://github.com:8443/demo/app/releases/download/v1.2.3+abc/name",
            false,
        ),
        (
            "https://github.com/demo/app/releases/download/v1.2.3%2Fabc/name",
            false,
        ),
        (
            "https://github.com/demo/app/releases/download/v1.2.3%5Cabc/name",
            false,
        ),
        (
            "https://github.com/demo/app/releases/download/%2E/name",
            false,
        ),
    ] {
        assert_eq!(
            client.asset_url(&c, url, "v1.2.3+abc", "name").is_ok(),
            ok,
            "{url}"
        );
    }
}

mod native;
mod roundtrip;

#[tokio::test]
#[ignore = "builds two complete offline CLI copies, run explicitly on Windows CI"]
async fn native_release_roundtrip() {
    roundtrip::verify().await;
}

use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::Mutex,
    thread,
};

struct Server {
    addr: std::net::SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = TcpStream::connect(self.addr);
        self.worker.take().unwrap().join().unwrap();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    None,
    Hash,
    Size,
    Missing,
    WrongName,
    Duplicate,
    TooLarge,
    InvalidJson,
}

fn package(zip: bool, bytes: &[u8], fault: Fault) -> Vec<u8> {
    let name = match (fault, zip) {
        (Fault::WrongName, _) => "unrelated",
        (_, true) => "arbitrate.exe",
        _ => "arbitrate",
    };
    if zip {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
        writer.finish().unwrap().into_inner()
    } else {
        let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut header = tar::Header::new_gnu();
        let size = if fault == Fault::TooLarge {
            128 * 1024 * 1024 + 1
        } else {
            bytes.len() as u64
        };
        header.set_size(size);
        header.set_mode(0o755);
        if fault == Fault::TooLarge {
            use std::io::Read;
            archive
                .append_data(&mut header, name, std::io::repeat(1).take(size))
                .unwrap();
        } else {
            archive.append_data(&mut header, name, bytes).unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap()
    }
}

fn mock_release(os: &'static str, arch: &'static str, bytes: &[u8]) -> (Server, Upgrader) {
    fixture(os, arch, bytes, Fault::None)
}

fn fixture(os: &'static str, arch: &'static str, bytes: &[u8], fault: Fault) -> (Server, Upgrader) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let filename = match (os, arch) {
        ("macos", "x86_64") => "arbitrate_1.2.3_darwin_amd64.tar.gz",
        ("macos", "aarch64") => "arbitrate_1.2.3_darwin_arm64.tar.gz",
        ("linux", "x86_64") => "arbitrate_1.2.3_linux_amd64.tar.gz",
        ("linux", "aarch64") => "arbitrate_1.2.3_linux_arm64.tar.gz",
        ("windows", "x86_64") => "arbitrate_1.2.3_windows_amd64.zip",
        ("windows", "aarch64") => "arbitrate_1.2.3_windows_arm64.zip",
        _ => panic!("unsupported fixture"),
    };
    let data = package(os == "windows", bytes, fault);
    let checksum = "arbitrate_1.2.3_checksums.txt";
    let digest = if fault == Fault::Hash {
        "0".repeat(64)
    } else {
        format!("{:x}", Sha256::digest(&data))
    };
    let sums = format!("# sums\n{digest}  {filename}\n").into_bytes();
    let asset = |name: &str, size: usize| serde_json::json!({"name":name,"size":size,"browser_download_url":format!("{base}/demo/app/releases/download/v1.2.3/{name}")});
    let mut assets = vec![asset(checksum, sums.len())];
    if fault != Fault::Missing {
        assets.push(asset(
            filename,
            data.len() + usize::from(fault == Fault::Size),
        ));
    }
    if fault == Fault::Duplicate {
        assets.push(asset(filename, 0));
    }
    let metadata = if fault == Fault::InvalidJson {
        vec![b'{']
    } else {
        serde_json::to_vec(
            &serde_json::json!({"tag_name":"v1.2.3","body":"changes","assets":assets}),
        )
        .unwrap()
    };
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    let worker = thread::spawn(move || {
        for connection in listener.incoming() {
            let mut socket = connection.unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
                    return;
                }
                if line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            let path = request.split_whitespace().nth(1).unwrap().to_string();
            log.lock().unwrap().push(request);
            let body = if path == "/repos/demo/app/releases/latest" {
                &metadata
            } else if path == format!("/demo/app/releases/download/v1.2.3/{filename}") {
                &data
            } else if path == format!("/demo/app/releases/download/v1.2.3/{checksum}") {
                &sums
            } else {
                panic!("bad request path {path}")
            };
            if write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .is_ok()
            {
                let _ = socket.write_all(body);
            }
        }
    });
    let server = Server {
        addr,
        worker: Some(worker),
        requests,
    };
    let service = Upgrader {
        channel: Channel::new("demo", "app"),
        current: "0.1.0",
        release: true,
        os,
        arch,
        http: github::Github::local(&base),
        cache: CheckCache::new(None, "demo", "app", true),
        progress: None,
        target: None,
    };
    (server, service)
}

#[tokio::test]
async fn extraction_reads_only_the_verified_download() {
    let (_server, service) = mock_release("linux", "x86_64", b"verified");
    let dir = tempfile::tempdir().unwrap();
    let channel = service.channel.as_ref().unwrap();
    let release = service.http.latest(channel).await.unwrap();
    let selected = asset::select(
        channel,
        "1.2.3",
        "linux",
        "x86_64",
        release.assets.as_ref().unwrap(),
    )
    .unwrap();
    let archive = service
        .http
        .download(
            dir.path(),
            channel,
            &release.tag_name,
            selected.archive,
            selected.checksum,
            &CancelSource::new().1,
        )
        .await
        .unwrap();

    // The worker must consume the verified handle even if other archives
    // appear in the staging directory before extraction.
    #[cfg(unix)]
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    let path = dir.path().join(".arbitrate-asset-other");
    let other = package(false, b"unverified", Fault::None);
    std::fs::write(&path, &other).unwrap();
    let candidate = archive::extract(archive, dir.path(), selected.binary, selected.zip).unwrap();
    assert_eq!(std::fs::read(candidate.path()).unwrap(), b"verified");
    assert_eq!(std::fs::read(path).unwrap(), other);
}

#[tokio::test]
async fn all_six_archives_are_verified_without_installing() {
    for os in ["macos", "linux", "windows"] {
        for arch in ["aarch64", "x86_64"] {
            let (server, mut service) = mock_release(os, arch, b"new");
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("renamed-app");
            std::fs::write(&path, "old").unwrap();
            std::fs::write(path.with_extension("old"), "backup").unwrap();
            service.target = Some(path.clone());
            let result = service
                .run(
                    UpgradeRunOpts {
                        dry_run: true,
                        allow_dev: false,
                    },
                    CancelSource::new().1,
                )
                .await
                .unwrap();
            assert_eq!(
                result,
                UpgradeOutcome::DryRunVerified {
                    from: "0.1.0".into(),
                    to: "v1.2.3".into()
                }
            );
            assert_eq!(std::fs::read(&path).unwrap(), b"old");
            assert_eq!(
                std::fs::read(path.with_extension("old")).unwrap(),
                b"backup"
            );
            assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.len(), 3);
            assert!(requests[0].contains("/releases/latest "));
            assert!(requests[1].contains("checksums.txt "));
            for request in requests.iter() {
                let h = request.to_ascii_lowercase();
                assert!(h.contains("authorization: bearer fixture-token"));
                assert!(h.contains("user-agent: arbitrate-upgrader"));
                assert!(!h.contains("accept-encoding: gzip"));
            }
        }
    }
}

#[tokio::test]
async fn forced_run_cannot_skip_verification() {
    for (fault, count) in [
        (Fault::Hash, 3),
        (Fault::Size, 3),
        (Fault::Missing, 1),
        (Fault::Duplicate, 1),
        (Fault::WrongName, 3),
        (Fault::InvalidJson, 1),
        (Fault::TooLarge, 3),
    ] {
        let (server, mut service) = fixture("linux", "aarch64", b"bad", fault);
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("program");
        std::fs::write(&path, "old").unwrap();
        service.target = Some(path.clone());
        service.release = false;
        assert!(matches!(
            service
                .run(UpgradeRunOpts::default(), CancelSource::new().1)
                .await,
            Err(UpgradeError::DevBuildBlocked(_))
        ));
        assert!(server.requests.lock().unwrap().is_empty());
        let result = service
            .run(
                UpgradeRunOpts {
                    allow_dev: true,
                    dry_run: false,
                },
                CancelSource::new().1,
            )
            .await;
        assert!(result.is_err());
        assert_eq!(server.requests.lock().unwrap().len(), count);
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }
}

#[tokio::test]
async fn check_and_run_use_one_release_request_and_separate_streams() {
    use crate::cli::upgrade::{Request, run_with_io};
    for current in ["0.1.0", "1.2.3", "2.0.0"] {
        let (server, mut service) = mock_release("linux", "x86_64", b"new");
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("demo");
        std::fs::write(&path, "old").unwrap();
        service.current = current;
        service.release = false;
        service.target = Some(path.clone());
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = lines.clone();
        let service = service.with_progress(move |line| sink.lock().unwrap().push(line.to_owned()));
        let (mut out, mut err) = (vec![], vec![]);
        let signal = CancelSource::new().1;
        assert_eq!(
            run_with_io(
                Request::Check,
                current,
                &service,
                signal.clone(),
                &mut out,
                &mut err
            )
            .await,
            0
        );
        let expected = if current == "0.1.0" {
            "arbitrate update available: 0.1.0 → v1.2.3\nRun `arbitrate -upgrade` to install.\n"
                .to_owned()
        } else {
            format!("arbitrate is up to date ({current})\n")
        };
        assert_eq!(out, expected.as_bytes());
        assert!(err.is_empty() && lines.lock().unwrap().is_empty());
        assert_eq!(server.requests.lock().unwrap().len(), 1);
        out.clear();
        let request = Request::Run(UpgradeRunOpts {
            dry_run: true,
            allow_dev: true,
        });
        assert_eq!(
            run_with_io(request, current, &service, signal, &mut out, &mut err).await,
            0
        );
        assert!(err.is_empty() && out.is_empty());
        let lines = lines.lock().unwrap();
        assert_eq!(lines[0], "upgrade: checking demo/app for releases…");
        if current == "0.1.0" {
            assert_eq!(server.requests.lock().unwrap().len(), 4);
            assert!(
                lines[1]
                    .starts_with("upgrade: 0.1.0 → v1.2.3 (arbitrate_1.2.3_linux_amd64.tar.gz, ")
            );
            assert!(lines[2].contains("dry-run OK"));
            assert_eq!(lines.len(), 3);
        } else {
            assert_eq!(server.requests.lock().unwrap().len(), 2);
            assert_eq!(
                lines[1],
                format!("upgrade: already on {current} (latest is v1.2.3)")
            );
            assert_eq!(lines.len(), 2);
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        if current == "0.1.0" {
            // Also verify non-dry-run installation emits the installed progress line and writes target.
            let install_lines = Arc::new(Mutex::new(Vec::new()));
            let sink = install_lines.clone();
            let (_live_server, mut live) = mock_release("linux", "x86_64", b"new");
            live.current = current;
            live.release = false;
            live.target = Some(path.clone());
            let live = live.with_progress(move |line| sink.lock().unwrap().push(line.to_owned()));
            let (mut out2, mut err2) = (vec![], vec![]);
            assert_eq!(
                run_with_io(
                    Request::Run(UpgradeRunOpts {
                        dry_run: false,
                        allow_dev: true,
                    }),
                    current,
                    &live,
                    CancelSource::new().1,
                    &mut out2,
                    &mut err2,
                )
                .await,
                0
            );
            assert!(out2.is_empty() && err2.is_empty());
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
            let recorded = install_lines.lock().unwrap();
            assert!(
                recorded.last().unwrap().starts_with(&format!(
                    "upgrade: installed v1.2.3 at {} (",
                    path.display()
                )),
                "got {recorded:?}"
            );
        }
    }
}

#[tokio::test]
async fn startup_opt_out_and_cache_survive_restart() {
    const CHILD: &str = "ARBITRATE_TEST_PROBE_CHILD";
    if let Ok(mode) = std::env::var(CHILD) {
        let (server, mut service) = mock_release("linux", "x86_64", b"unused");
        let home = std::env::current_dir().unwrap().join("test-probe-cache");
        service.cache = CheckCache::new(Some(home), "demo", "app", false);
        let signal = CancelSource::new().1;
        let tag = service.probe_on_start(signal.clone()).await;
        let requests = || server.requests.lock().unwrap().len();
        if mode == "disabled" {
            assert_eq!(tag, None);
            assert_eq!(requests(), 0);
            assert_eq!(service.check(signal).await.unwrap().unwrap().tag, "v1.2.3");
            assert_eq!(requests(), 1);
        } else {
            assert_eq!(tag.as_deref(), Some("v1.2.3"));
            assert_eq!(requests(), usize::from(mode == "online"));
        }
        println!("probe assertions passed");
        return;
    }

    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("test-probe-cache");
    let run = |mode: &str| {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .current_dir(root.path())
            .args([
                "--exact",
                "upgrade::tests::startup_opt_out_and_cache_survive_restart",
                "--nocapture",
            ])
            .env(CHILD, mode)
            .env_remove("SEEK_NO_UPGRADE_CHECK");
        if mode == "disabled" {
            child.env("SEEK_NO_UPGRADE_CHECK", "0");
        } else if mode == "online" {
            child.env("SEEK_NO_UPGRADE_CHECK", "");
        }
        let output = child.output().unwrap();
        assert!(output.status.success(), "{mode}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("probe assertions passed"));
    };
    run("disabled");
    assert!(!home.exists());
    run("online");
    let path = home.join("upgrade-check.json");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let modified = path.metadata().unwrap().modified().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    for mode in ["disabled", "restart"] {
        run(mode);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);
    }
}

#[tokio::test]
async fn startup_cache_recovers_and_explicit_check_ignores_it() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let path = home.join("upgrade-check.json");
    let (server, mut service) = mock_release("linux", "x86_64", b"unused");
    service.cache = CheckCache::new(Some(home.clone()), "demo", "app", false);
    let signal = CancelSource::new().1;
    let service = Arc::new(service);
    let port: Arc<dyn UpgradeService> = service.clone();
    let probe = || {
        service
            .cache
            .probe_with("0.1.0", false, signal.clone(), || {
                port.check(signal.clone())
            })
    };
    assert_eq!(probe().await.as_deref(), Some("v1.2.3"));
    assert_eq!(probe().await.as_deref(), Some("v1.2.3"));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    assert_eq!(
        port.check(signal.clone()).await.unwrap().unwrap().notes,
        "changes"
    );
    assert_eq!(server.requests.lock().unwrap().len(), 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(home.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    let before = std::fs::read(&path).unwrap();
    let mut invalid = port.load_check_cache().unwrap();
    invalid.channel_repo = "wrong".into();
    assert!(port.save_check_cache(&invalid).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    for bytes in [
        b"broken".as_slice(),
        br#"{"schema_version":2,"channel_owner":"demo","channel_repo":"app","checked_at":2000000000,"latest_tag":"v2.0.0"}"#,
        br#"{"schema_version":1,"channel_owner":"demo","channel_repo":"app","checked_at":"2026-12-17T00:00:00Z","latest_tag":"v2.0.0"}"#,
        br#"{"schema_version":1,"channel_owner":"demo","checked_at":2000000000,"latest_tag":"v2.0.0"}"#,
        r#"{"schema_version":1,"channel_owner":"demo","channel_repo":"app","checked_at":2000000000,"latest_tag":"v1.2.3 · hash"}"#.as_bytes(),
        br#"{"schema_version":1,"channel_owner":"demo","channel_repo":"app","checked_at":2000000000,"latest_tag":"not-semver"}"#,
    ] {
        std::fs::write(&path, bytes).unwrap();
        assert!(port.load_check_cache().is_none(), "expected invalid cache for {:?}", String::from_utf8_lossy(bytes));
        assert_eq!(probe().await.as_deref(), Some("v1.2.3"));
    }
    assert_eq!(server.requests.lock().unwrap().len(), 8);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(probe().await.as_deref(), Some("v1.2.3"));
    assert!(path.is_dir());
}

#[tokio::test]
async fn probe_timeout_is_cached_but_parent_cancellation_is_not() {
    let root = tempfile::tempdir().unwrap();
    let mut cache = CheckCache::new(Some(root.path().to_owned()), "demo", "app", false);
    cache.timeout = std::time::Duration::from_millis(20);
    let (source, cancel) = CancelSource::new();
    let result = cache
        .probe_with("0.1.0", false, cancel, || async {
            source.cancel();
            std::future::pending().await
        })
        .await;
    assert_eq!(result, None);
    assert!(cache.load().is_none());
    assert_eq!(
        cache
            .probe_with("0.1.0", false, CancelSource::new().1, std::future::pending)
            .await,
        None
    );
    assert_eq!(cache.load().unwrap().latest_tag, "");
    // Timeout negative cache suppresses the next probe within 24h.
    assert_eq!(
        cache
            .probe_with("0.1.0", false, CancelSource::new().1, || async {
                panic!("timed-out negative cache must suppress next probe")
            })
            .await,
        None
    );
}

#[test]
fn asset_selection_rejects_wrong_product_version_extension_arch_and_checksums() {
    let c = Channel::new("demo", "app").unwrap();
    let make = |name: &str| asset::Asset {
        name: name.into(),
        browser_download_url: format!(
            "https://github.com/demo/app/releases/download/v1.2.3/{name}"
        ),
        size: 10,
    };
    let sums = "arbitrate_1.2.3_checksums.txt";
    let linux = "arbitrate_1.2.3_linux_amd64.tar.gz";
    let win = "arbitrate_1.2.3_windows_amd64.zip";

    for (os, arch, names) in [
        // Wrong product name
        (
            "linux",
            "x86_64",
            vec!["seek_1.2.3_linux_amd64.tar.gz", sums],
        ),
        // Wrong version
        (
            "linux",
            "x86_64",
            vec!["arbitrate_1.2.4_linux_amd64.tar.gz", sums],
        ),
        // Wrong extensions (.tgz, .zip on Linux, .tar.gz on Windows)
        (
            "linux",
            "x86_64",
            vec!["arbitrate_1.2.3_linux_amd64.tgz", sums],
        ),
        (
            "linux",
            "x86_64",
            vec!["arbitrate_1.2.3_linux_amd64.zip", sums],
        ),
        (
            "windows",
            "x86_64",
            vec!["arbitrate_1.2.3_windows_amd64.tar.gz", sums],
        ),
        // Architecture alias (x86_64 instead of amd64)
        (
            "linux",
            "x86_64",
            vec!["arbitrate_1.2.3_linux_x86_64.tar.gz", sums],
        ),
        // Missing checksums asset
        ("linux", "x86_64", vec![linux]),
        ("windows", "x86_64", vec![win]),
        // Duplicate archive or duplicate checksums asset
        ("linux", "x86_64", vec![linux, linux, sums]),
        ("linux", "x86_64", vec![linux, sums, sums]),
    ] {
        let assets: Vec<_> = names.iter().map(|n| make(n)).collect();
        assert!(
            asset::select(&c, "1.2.3", os, arch, &assets).is_err(),
            "unexpectedly selected asset for {os}/{arch}: {names:?}"
        );
    }
}

#[test]
fn display_sizes_and_unknown_platform() {
    assert_eq!(human_bytes(1023), "1023 B");
    assert_eq!(human_bytes(1536), "1.5 KB");
    assert_eq!(human_bytes(1 << 20), "1.00 MB");
    assert_eq!(human_bytes(1 << 30), "1.00 GB");
    let c = Channel::new("a", "b").unwrap();
    assert!(matches!(
        asset::select(&c, "1.0.0", "linux", "riscv64", &[]),
        Err(UpgradeError::Other(_))
    ));
}

#[test]
fn release_identity_is_compiled_into_the_binary() {
    const CHILD: &str = "ARBITRATE_TEST_RELEASE_ID_CHILD";
    let compiled = option_env!("ARBITRATE_RELEASE_BUILD") == Some("1");
    assert_eq!(IS_RELEASE_BUILD, compiled);
    assert_eq!(Upgrader::new(false).is_dev_build(), !IS_RELEASE_BUILD);
    if std::env::var_os(CHILD).is_some() {
        return;
    }
    let exe = std::env::current_exe().unwrap();
    for runtime_val in ["1", "0", ""] {
        let status = std::process::Command::new(&exe)
            .args([
                "--exact",
                "upgrade::tests::release_identity_is_compiled_into_the_binary",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("ARBITRATE_RELEASE_BUILD", runtime_val)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "runtime ARBITRATE_RELEASE_BUILD={runtime_val:?} altered compiled identity"
        );
    }
}

#[tokio::test]
async fn unconfigured_and_forbidden_channels_never_probe() {
    let (server, mut service) = mock_release("linux", "x86_64", b"new");
    let root = tempfile::tempdir().unwrap();
    service.target = Some(root.path().join("absent"));
    service.cache = CheckCache::new(Some(root.path().to_owned()), "demo", "app", false);
    let signal = CancelSource::new().1;
    for reason in [
        UpgradeError::Unconfigured,
        UpgradeError::ForbiddenChannel("blocked".into()),
    ] {
        service.channel = Err(reason.clone());
        assert!(!service.channel_configured());
        assert_eq!(service.check(signal.clone()).await, Err(reason.clone()));
        assert_eq!(
            service
                .run(
                    UpgradeRunOpts {
                        allow_dev: true,
                        dry_run: false
                    },
                    signal.clone()
                )
                .await,
            Err(reason)
        );
        assert_eq!(service.probe_on_start(signal.clone()).await, None);
    }
    service.channel = Channel::new("demo", "app");
    service.release = false;
    assert_eq!(service.probe_on_start(signal).await, None);
    assert!(server.requests.lock().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn tui_receives_only_download_progress_and_owns_the_final_outcome() {
    let (_server, mut service) = mock_release("linux", "x86_64", b"new");
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("demo");
    std::fs::write(&path, "old").unwrap();
    service.current = "0.1.0";
    service.target = Some(path);
    let messages = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = messages.clone();
    let service =
        service.with_download_progress(move |line| sink.lock().unwrap().push(line.into()));
    let result = service
        .run(
            UpgradeRunOpts {
                dry_run: true,
                allow_dev: true,
            },
            CancelSource::new().1,
        )
        .await
        .unwrap();
    assert!(matches!(result, UpgradeOutcome::DryRunVerified { .. }));
    let messages = messages.lock().unwrap();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("arbitrate_1.2.3_linux_amd64.tar.gz"));
}
