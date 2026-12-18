use super::*;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;

struct Loopback {
    listener: TcpListener,
    base: String,
}

impl Loopback {
    fn bind() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        Self { listener, base }
    }

    fn receive(&self) -> (TcpStream, String) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match self.listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err)
                    if err.kind() == io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(err) => panic!("accept fixture connection: {err}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut request = String::new();
        loop {
            let before = request.len();
            let read = reader.read_line(&mut request).unwrap();
            assert!(read > 0);
            if &request[before..] == "\r\n" {
                break;
            }
        }
        (stream, request.to_ascii_lowercase())
    }

    fn assert_idle(&self) {
        assert_eq!(
            self.listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

fn respond(mut stream: TcpStream, status: &str, extra: &str, body: &str) {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn channel() -> Channel {
    Channel::new("fixture-owner", "fixture-repo").unwrap()
}

fn api_headers(request: &str) {
    assert!(
        request.starts_with("get /repos/fixture-owner/fixture-repo/releases/latest http/1.1\r\n")
    );
    assert!(request.contains("\r\nuser-agent: arbitrate-upgrader\r\n"));
    assert!(request.contains("\r\naccept: application/vnd.github+json\r\n"));
    assert!(request.contains("\r\nx-github-api-version: 2022-11-28\r\n"));
}

#[test]
fn token_prefers_trimmed_primary() {
    assert_eq!(
        token(Some(" first \t"), Some("second")).as_deref(),
        Some("first")
    );
    assert_eq!(
        token(Some(" \n"), Some("\tsecond\n")).as_deref(),
        Some("second")
    );
    assert_eq!(token(None, Some(" ")), None);
}

#[tokio::test]
async fn api_status_messages_omit_secrets() {
    for (status, message) in [
        ("403 Forbidden", "rate-limited or authentication required"),
        ("404 Not Found", "no releases published for"),
        ("500 Internal Server Error", "HTTP 500"),
    ] {
        let server = Loopback::bind();
        let github = Github::local(&server.base);
        let worker = thread::spawn(move || {
            let (stream, request) = server.receive();
            api_headers(&request);
            assert!(request.contains("\r\nauthorization: bearer fixture-token\r\n"));
            respond(
                stream,
                status,
                "",
                "fixture-token https://example.com/path?signature=fixture-signature",
            );
            server
        });
        let Err(err) = github.latest(&channel()).await else {
            panic!("HTTP failure accepted")
        };
        let error = err.to_string();
        assert!(error.contains(message), "{error}");
        assert!(!error.contains("fixture-token"));
        assert!(!error.contains("fixture-signature"));
        worker.join().unwrap().assert_idle();
    }
}

#[tokio::test]
async fn anonymous_errors_are_bounded_and_signed_urls_are_omitted() {
    for (body, expected) in [
        ("a".repeat(600), "a".repeat(512)),
        (
            "see https://fixture.invalid/?signature=secret".into(),
            String::new(),
        ),
    ] {
        let server = Loopback::bind();
        let mut github = Github::local(&server.base);
        github.auth = None;
        let worker = thread::spawn(move || {
            let (stream, request) = server.receive();
            api_headers(&request);
            assert!(!request.contains("\r\nauthorization:"));
            respond(stream, "500 Internal Server Error", "", &body);
        });
        let Err(UpgradeError::Network(error)) = github.latest(&channel()).await else {
            panic!("HTTP failure accepted");
        };
        let detail = error
            .strip_prefix("HTTP 500 Internal Server Error ")
            .unwrap();
        assert_eq!(detail, expected);
        worker.join().unwrap();
    }
}

#[tokio::test]
async fn api_rejects_redirects_and_malformed_json() {
    let server = Loopback::bind();
    let target = Loopback::bind();
    let github = Github::local(&server.base);
    let location = format!("Location: {}/?signature=secret\r\n", target.base);
    let worker = thread::spawn(move || {
        let (stream, _) = server.receive();
        respond(stream, "302 Found", &location, "");
        let (stream, _) = server.receive();
        respond(stream, "200 OK", "", "{");
        server
    });
    let Err(err) = github.latest(&channel()).await else {
        panic!("API redirect accepted")
    };
    assert!(err.to_string().contains("HTTP 302"));
    assert!(!err.to_string().contains("signature"));
    target.assert_idle();
    assert!(matches!(
        github.latest(&channel()).await,
        Err(UpgradeError::Network(_))
    ));
    worker.join().unwrap().assert_idle();
}

#[tokio::test]
async fn redirects_never_restore_an_asset_bearer_token() {
    let origin = Loopback::bind();
    let mirror = Loopback::bind();
    let github = Github::local(&origin.base);
    let asset = "arbitrate_1.2.3_checksums.txt";
    let origin_path = format!("/fixture-owner/fixture-repo/releases/download/v1.2.3/{asset}");
    let origin_url = format!("{}{origin_path}", origin.base);
    let mirror_location = format!("Location: {}/mirror?signature=secret\r\n", mirror.base);
    let return_location = format!(
        "Location: {}/other-owner/other-repo/releases/download/v1.2.3/{asset}\r\n",
        origin.base
    );
    let worker = thread::spawn(move || {
        let (stream, request) = origin.receive();
        assert!(request.starts_with(&format!("get {origin_path} ")));
        assert!(request.contains("\r\nauthorization: bearer fixture-token\r\n"));
        respond(stream, "302 Found", &mirror_location, "");

        let (stream, request) = mirror.receive();
        assert!(request.starts_with("get /mirror?signature=secret "));
        assert!(!request.contains("\r\nauthorization:"));
        respond(
            stream,
            "307 Temporary Redirect",
            "Location: /relative\r\n",
            "",
        );

        let (stream, request) = mirror.receive();
        assert!(request.starts_with("get /relative "));
        assert!(!request.contains("\r\nauthorization:"));
        respond(stream, "308 Permanent Redirect", &return_location, "");

        let (stream, request) = origin.receive();
        assert!(request.starts_with("get /other-owner/other-repo/"));
        assert!(!request.contains("\r\nauthorization:"));
        respond(stream, "200 OK", "", "verified destination");
    });
    let url = github
        .asset_url(&channel(), &origin_url, "v1.2.3", asset)
        .unwrap();
    let body = github.get(url, false).await.unwrap().text().await.unwrap();
    assert_eq!(body, "verified destination");
    worker.join().unwrap();
}

#[tokio::test]
async fn download_rejects_redirect_loops_and_insecure_destinations() {
    for location in [
        "/archive",
        "http://example.invalid/archive?signature=secret",
    ] {
        let server = Loopback::bind();
        let github = Github::local(&server.base);
        let url = Url::parse(&format!("{}/archive", server.base)).unwrap();
        let worker = thread::spawn(move || {
            let (stream, _) = server.receive();
            respond(
                stream,
                "302 Found",
                &format!("Location: {location}\r\n"),
                "",
            );
            server
        });
        let err = github.get(url, false).await.unwrap_err();
        assert!(matches!(err, UpgradeError::Verification(_)));
        assert!(!err.to_string().contains("signature"));
        worker.join().unwrap().assert_idle();
    }
}

#[tokio::test]
async fn header_budget_expires_before_total_budget() {
    let server = Loopback::bind();
    let mut github = Github::local(&server.base);
    github.total = Duration::from_secs(5);
    github.headers = Duration::from_millis(200);
    let (release, held) = mpsc::channel();
    let worker = thread::spawn(move || {
        let (_stream, _) = server.receive();
        held.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let Err(err) = github.latest(&channel()).await else {
        panic!("headers unexpectedly received")
    };
    assert!(err.to_string().contains("response headers timed out"));
    release.send(()).unwrap();
    worker.join().unwrap();
}

#[tokio::test]
async fn body_read_uses_remaining_request_budget() {
    let server = Loopback::bind();
    let mut github = Github::local(&server.base);
    github.total = Duration::from_millis(300);
    github.headers = Duration::from_secs(5);
    let url = Url::parse(&format!("{}/archive?signature=secret", server.base)).unwrap();
    let (release, held) = mpsc::channel();
    let worker = thread::spawn(move || {
        let (mut stream, _) = server.receive();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\na")
            .unwrap();
        held.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let mut response = github.get(url, false).await.unwrap();
    assert_eq!(&response.chunk().await.unwrap().unwrap()[..], b"a");
    let error = transport(response.chunk().await.unwrap_err());
    assert!(matches!(error, UpgradeError::Network(_)));
    assert!(!error.to_string().contains("signature"));
    release.send(()).unwrap();
    worker.join().unwrap();
}

#[tokio::test]
async fn interrupted_archive_keeps_staging_directory_empty() {
    let server = Loopback::bind();
    let github = Github::local(&server.base);
    let dir = tempfile::tempdir().unwrap();
    let tag = "v1.2.3";
    let asset = Asset {
        name: "arbitrate_1.2.3_linux_amd64.tar.gz".into(),
        browser_download_url: format!(
            "{}/fixture-owner/fixture-repo/releases/download/{tag}/arbitrate_1.2.3_linux_amd64.tar.gz",
            server.base
        ),
        size: 3,
    };
    let sums = Asset {
        name: "arbitrate_1.2.3_checksums.txt".into(),
        browser_download_url: format!(
            "{}/fixture-owner/fixture-repo/releases/download/{tag}/arbitrate_1.2.3_checksums.txt",
            server.base
        ),
        size: 0,
    };
    let worker = thread::spawn(move || {
        let (stream, request) = server.receive();
        assert!(request.contains("arbitrate_1.2.3_checksums.txt "));
        assert!(request.contains("\r\nauthorization: bearer fixture-token\r\n"));
        respond(
            stream,
            "200 OK",
            "",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  arbitrate_1.2.3_linux_amd64.tar.gz\n",
        );
        let (mut stream, request) = server.receive();
        assert!(request.contains("arbitrate_1.2.3_linux_amd64.tar.gz "));
        assert!(request.contains("\r\nauthorization: bearer fixture-token\r\n"));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 3\r\n\r\na")
            .unwrap();
        server
    });
    let result = github
        .download(
            dir.path(),
            &channel(),
            tag,
            &asset,
            &sums,
            &arbitrate_tools::cancel::CancelSource::new().1,
        )
        .await;
    assert!(
        matches!(result, Err(UpgradeError::Network(_))),
        "{result:?}"
    );
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    worker.join().unwrap().assert_idle();
}

#[tokio::test]
async fn cancelling_during_archive_download_cleans_staging() {
    use crate::upgrade::{CheckCache, Upgrader};
    use arbitrate_tools::cancel::CancelSource;
    use arbitrate_tui::ports::{UpgradeRunOpts, UpgradeService};

    let server = Loopback::bind();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("arbitrate");
    std::fs::write(&target, b"original").unwrap();
    let release_base = format!(
        "{}/fixture-owner/fixture-repo/releases/download/v1.2.3",
        server.base
    );
    let metadata = serde_json::json!({
        "tag_name": "v1.2.3",
        "assets": [
            {"name": "arbitrate_1.2.3_linux_amd64.tar.gz", "browser_download_url": format!("{release_base}/arbitrate_1.2.3_linux_amd64.tar.gz"), "size": 3},
            {"name": "arbitrate_1.2.3_checksums.txt", "browser_download_url": format!("{release_base}/arbitrate_1.2.3_checksums.txt")}
        ]
    });
    let upgrade = Upgrader {
        channel: Ok(channel()),
        current: "1.0.0",
        release: true,
        os: "linux",
        arch: "x86_64",
        http: Github::local(&server.base),
        cache: CheckCache::new(None, "fixture-owner", "fixture-repo", true),
        progress: None,
        target: Some(target.clone()),
    };
    let (release, held) = mpsc::channel();
    let worker = thread::spawn(move || {
        let (stream, request) = server.receive();
        api_headers(&request);
        respond(stream, "200 OK", "", &metadata.to_string());

        let (stream, request) = server.receive();
        assert!(request.contains("arbitrate_1.2.3_checksums.txt "));
        respond(
            stream,
            "200 OK",
            "",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  arbitrate_1.2.3_linux_amd64.tar.gz\n",
        );

        let (mut stream, request) = server.receive();
        assert!(request.contains("arbitrate_1.2.3_linux_amd64.tar.gz "));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\na")
            .unwrap();
        held.recv_timeout(Duration::from_secs(8)).unwrap();
        server
    });
    let (source, signal) = CancelSource::new();
    let cancel_after_staging = async {
        timeout(Duration::from_secs(5), async {
            loop {
                if dir.path().read_dir().unwrap().flatten().any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".arbitrate-asset-")
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        source.cancel();
    };
    let (result, ()) = tokio::join!(
        upgrade.run(
            UpgradeRunOpts {
                dry_run: false,
                allow_dev: false
            },
            signal
        ),
        cancel_after_staging,
    );
    release.send(()).unwrap();
    worker.join().unwrap().assert_idle();
    assert!(matches!(result, Err(UpgradeError::Cancelled)));
    assert_eq!(std::fs::read(target).unwrap(), b"original");
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[tokio::test]
async fn release_rejects_draft_or_prerelease_and_accepts_null_body_or_assets() {
    for (payload, expect_ok) in [
        (r#"{"tag_name":"v1.2.3","draft":true}"#, false),
        (r#"{"tag_name":"v1.2.3","prerelease":true}"#, false),
        (r#"{"tag_name":"v1.2.3","body":null,"assets":null}"#, true),
        (r#"{"tag_name":"v1.2.3"}"#, true),
    ] {
        let server = Loopback::bind();
        let github = Github::local(&server.base);
        let body = payload.to_owned();
        let worker = thread::spawn(move || {
            let (stream, request) = server.receive();
            api_headers(&request);
            respond(stream, "200 OK", "", &body);
            server
        });
        let result = github.latest(&channel()).await;
        worker.join().unwrap().assert_idle();
        if expect_ok {
            let Ok(rel) = result else {
                panic!("expected valid stable release for {payload}");
            };
            assert_eq!(rel.tag_name, "v1.2.3");
            assert!(rel.body.is_none());
            assert!(rel.assets.is_none());
        } else {
            let Err(err) = result else {
                panic!("expected rejection for {payload}");
            };
            assert!(
                matches!(err, UpgradeError::Verification(_)),
                "{payload}: {err:?}"
            );
        }
    }
}

#[tokio::test]
async fn redirect_limits_same_host_repo_hop_and_invalid_initial_url() {
    // 1. Direct hop-1 redirect on the same host to a different repository strips Bearer auth.
    let server = Loopback::bind();
    let github = Github::local(&server.base);
    let url = Url::parse(&format!(
        "{}/fixture-owner/fixture-repo/releases/download/v1.2.3/arbitrate_1.2.3_linux_amd64.tar.gz",
        server.base
    ))
    .unwrap();
    let other_repo = format!(
        "{}/fixture-owner/other-repo/releases/download/v1.2.3/arbitrate_1.2.3_linux_amd64.tar.gz",
        server.base
    );
    let worker = thread::spawn(move || {
        let (stream, request) = server.receive();
        assert!(request.contains("\r\nauthorization: bearer fixture-token\r\n"));
        respond(
            stream,
            "302 Found",
            &format!("Location: {other_repo}\r\n"),
            "",
        );
        let (stream, request) = server.receive();
        assert!(
            !request.contains("authorization:"),
            "same-host different-repo redirect must strip auth"
        );
        respond(stream, "200 OK", "", "ok");
        server
    });
    let resp = github.get(url, false).await.unwrap();
    assert_eq!(resp.text().await.unwrap(), "ok");
    worker.join().unwrap().assert_idle();

    // 2. Exceeding the 10-redirect hop cap fails cleanly without looping forever.
    let server = Loopback::bind();
    let github = Github::local(&server.base);
    let base = server.base.clone();
    let url = Url::parse(&format!("{base}/hop/0")).unwrap();
    let worker = thread::spawn(move || {
        for i in 0..=10 {
            let (stream, _) = server.receive();
            let next = format!("{base}/hop/{}", i + 1);
            respond(stream, "302 Found", &format!("Location: {next}\r\n"), "");
        }
        server
    });
    let err = github.get(url, false).await.unwrap_err();
    assert!(matches!(err, UpgradeError::Verification(_)), "{err:?}");
    worker.join().unwrap().assert_idle();

    // 3. Invalid initial download URL fails before any HTTP connection is opened.
    let server = Loopback::bind();
    let github = Github::local(&server.base);
    let dir = tempfile::tempdir().unwrap();
    let bad_asset = Asset {
        name: "arbitrate_1.2.3_linux_amd64.tar.gz".into(),
        browser_download_url: format!(
            "{}/other-owner/fixture-repo/releases/download/v1.2.3/arbitrate_1.2.3_linux_amd64.tar.gz",
            server.base
        ),
        size: 3,
    };
    let good_sums = Asset {
        name: "arbitrate_1.2.3_checksums.txt".into(),
        browser_download_url: format!(
            "{}/fixture-owner/fixture-repo/releases/download/v1.2.3/arbitrate_1.2.3_checksums.txt",
            server.base
        ),
        size: 0,
    };
    let err = github
        .download(
            dir.path(),
            &channel(),
            "v1.2.3",
            &bad_asset,
            &good_sums,
            &arbitrate_tools::cancel::CancelSource::new().1,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, UpgradeError::Verification(_)), "{err:?}");
    server.assert_idle();
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[tokio::test]
async fn expired_total_deadline_stops_redirect_before_next_hop() {
    let server = Loopback::bind();
    let mut github = Github::local(&server.base);
    github.total = Duration::from_millis(80);
    github.headers = Duration::from_secs(2);
    let base = server.base.clone();
    let url = Url::parse(&format!("{base}/slow-hop")).unwrap();
    let worker = thread::spawn(move || {
        let (stream, _) = server.receive();
        thread::sleep(Duration::from_millis(120));
        let _ = write!(
            &stream,
            "HTTP/1.1 302 Found\r\nConnection: close\r\nContent-Length: 0\r\nLocation: {base}/never-called\r\n\r\n"
        );
        server
    });
    let err = github.get(url, false).await.unwrap_err();
    assert!(matches!(err, UpgradeError::Network(_)), "{err:?}");
    worker.join().unwrap().assert_idle();
}
