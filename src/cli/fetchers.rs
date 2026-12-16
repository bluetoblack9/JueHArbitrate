//! Production source fetchers shared by CLI skill commands and session tools.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use arbitrate_state::skillmgr::{
    FetchError, GitFetchRequest, GitFetchResult, GitFetcher, MAX_ARCHIVE_EXTRACTED_BYTES,
    TarballFetcher,
};
use arbitrate_tools::bgjob::{CaptureStatus, SpawnSpec, capture_process};
use reqwest::{StatusCode, Url, redirect};

const HTTP_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REDIRECTS: usize = 5;
const GIT_CLONE_TIMEOUT: Duration = Duration::from_secs(120);
const GIT_REV_PARSE_TIMEOUT: Duration = Duration::from_secs(10);

/// Downloads an archive from a credential-free HTTPS source.
#[derive(Default)]
pub struct HttpTarballFetcher {
    #[cfg(test)]
    loopback: Option<std::net::SocketAddr>,
    #[cfg(test)]
    timeout: Option<Duration>,
}

impl HttpTarballFetcher {
    #[cfg(test)]
    fn for_loopback(address: std::net::SocketAddr, timeout: Duration) -> Self {
        assert!(address.ip().is_loopback());
        Self {
            loopback: Some(address),
            timeout: Some(timeout),
        }
    }

    fn transport_url(&self, url: Url) -> Url {
        #[cfg(test)]
        if let Some(address) = self.loopback
            && url.host_str() == Some("fixture.invalid")
        {
            let mut url = url;
            url.set_scheme("http").expect("HTTP fixture scheme");
            url.set_ip_host(address.ip()).expect("HTTP fixture address");
            url.set_port(Some(address.port()))
                .expect("HTTP fixture port");
            return url;
        }
        url
    }

    fn timeout(&self) -> Duration {
        #[cfg(test)]
        if let Some(timeout) = self.timeout {
            return timeout;
        }
        HTTP_TIMEOUT
    }
}

impl TarballFetcher for HttpTarballFetcher {
    fn fetch(&self, source: &str) -> Result<Vec<u8>, FetchError> {
        let url = Url::parse(source)
            .ok()
            .filter(is_credential_free_https)
            .ok_or_else(|| FetchError::new("archive source must use credential-free HTTPS"))?;
        let url = self.transport_url(url);
        let timeout = self.timeout();
        #[cfg(test)]
        let loopback = self.loopback;
        on_fetch_thread(move || async move {
            let builder =
                reqwest::Client::builder().redirect(redirect::Policy::custom(move |attempt| {
                    let url = attempt.url();
                    if attempt.previous().len() > MAX_REDIRECTS {
                        return attempt.error("too many archive redirects");
                    }
                    #[cfg(test)]
                    if let Some(address) = loopback
                        && url.scheme() == "http"
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.port_or_known_default() == Some(address.port())
                        && url
                            .host_str()
                            .map(|host| host.trim_matches(['[', ']']))
                            .and_then(|host| host.parse::<std::net::IpAddr>().ok())
                            == Some(address.ip())
                    {
                        return attempt.follow();
                    }
                    if is_credential_free_https(url) {
                        attempt.follow()
                    } else {
                        attempt.error("archive redirect must use credential-free HTTPS")
                    }
                }));
            #[cfg(test)]
            let builder = if loopback.is_some() {
                builder.no_proxy()
            } else {
                builder
            };
            let client = builder.build().map_err(http_error)?;
            tokio::time::timeout(timeout, read_archive(&client, url))
                .await
                .map_err(|_| FetchError::new("archive download timed out"))?
        })
    }
}

fn is_credential_free_https(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
}

async fn read_archive(client: &reqwest::Client, url: Url) -> Result<Vec<u8>, FetchError> {
    let mut response = client.get(url).send().await.map_err(http_error)?;
    if response.status() != StatusCode::OK {
        return Err(FetchError::new(format!(
            "archive download failed with HTTP status {}",
            response.status().as_u16()
        )));
    }
    let oversize = || FetchError::new("archive download exceeds the 32 MiB limit");
    if response
        .content_length()
        .is_some_and(|length| length > MAX_ARCHIVE_EXTRACTED_BYTES)
    {
        return Err(oversize());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(http_error)? {
        if bytes.len() as u64 + chunk.len() as u64 > MAX_ARCHIVE_EXTRACTED_BYTES {
            return Err(oversize());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn http_error(error: reqwest::Error) -> FetchError {
    let detail = if error.is_redirect() {
        "archive redirect rejected"
    } else {
        "archive download failed"
    };
    FetchError::new(format!("{detail}: {}", error.without_url()))
}

/// Clones a skill repository and returns the complete checkout and its commit.
pub struct GitSubprocessFetcher;

impl GitFetcher for GitSubprocessFetcher {
    fn fetch_repo(&self, request: &GitFetchRequest) -> Result<GitFetchResult, FetchError> {
        let (url, reference) = split_git_source(&request.url)?;
        let checkout_dir = request.dest_dir.clone();
        let destination = checkout_dir
            .to_str()
            .ok_or_else(|| FetchError::new("git checkout path must be UTF-8"))?;
        let mut args = vec!["clone".into(), "--depth=1".into(), "--quiet".into()];
        if let Some(reference) = reference {
            args.extend(["--branch".into(), reference.into()]);
        }
        args.extend(["--".into(), url.into(), destination.into()]);
        on_fetch_thread(move || async move {
            run_git(args, None, GIT_CLONE_TIMEOUT).await?;
            let output = run_git(
                vec!["--git-dir=.git".into(), "rev-parse".into(), "HEAD".into()],
                Some(&checkout_dir),
                GIT_REV_PARSE_TIMEOUT,
            )
            .await?;
            let commit = String::from_utf8_lossy(&output);
            let commit = commit.trim();
            if !matches!(commit.len(), 40 | 64)
                || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(FetchError::new(
                    "git rev-parse returned an invalid commit ID",
                ));
            }
            Ok(GitFetchResult {
                checkout_dir,
                resolved_commit: commit.into(),
            })
        })
    }
}

fn split_git_source(source: &str) -> Result<(&str, Option<&str>), FetchError> {
    let (url, reference) = source
        .split_once('#')
        .map_or((source, None), |(url, reference)| (url, Some(reference)));
    let invalid_argument = |value: &str| {
        value.is_empty() || value.trim() != value || value.starts_with('-') || value.contains('\0')
    };
    if invalid_argument(url) || reference.is_some_and(invalid_argument) {
        return Err(FetchError::new("invalid git source or ref"));
    }
    Ok((url, reference))
}

async fn run_git(
    args: Vec<String>,
    cwd: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<u8>, FetchError> {
    let operation = args
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .cloned()
        .unwrap_or_else(|| args[0].clone());
    let output = capture_process(
        SpawnSpec {
            program: PathBuf::from("git"),
            args,
            cwd: cwd.map(Path::to_owned),
            env: None,
        },
        vec![
            ("GIT_TERMINAL_PROMPT".into(), "0".into()),
            ("GIT_ASKPASS".into(), String::new()),
            ("SSH_ASKPASS".into(), String::new()),
            ("SSH_ASKPASS_REQUIRE".into(), "never".into()),
        ],
        timeout,
        None,
    )
    .await;
    if let Some(error) = output.cleanup_error {
        return Err(FetchError::new(format!(
            "git {operation} cleanup failed: {error}"
        )));
    }
    let error = match output.status {
        CaptureStatus::Exited(0) => return Ok(output.stdout),
        CaptureStatus::Exited(code) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            format!("exited with code {code}: {}", stderr.trim())
        }
        CaptureStatus::TimedOut => "timed out".into(),
        CaptureStatus::Cancelled => "was cancelled".into(),
        CaptureStatus::Failed(error) => error,
    };
    Err(FetchError::new(format!("git {operation} failed: {error}")))
}

// The caller may already be inside Tokio, including inside spawn_blocking.
fn on_fetch_thread<T, F>(operation: impl FnOnce() -> F + Send + 'static) -> Result<T, FetchError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, FetchError>>,
{
    std::thread::Builder::new()
        .name("arbitrate-skill-fetch".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| {
                    FetchError::new(format!("could not start skill fetch runtime: {error}"))
                })?;
            runtime.block_on(operation())
        })
        .map_err(|error| FetchError::new(format!("could not start skill fetch thread: {error}")))?
        .join()
        .map_err(|_| FetchError::new("skill fetch thread failed"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::time::Duration;

    const HTTPS_SOURCE: &str = "https://fixture.invalid/skill.tar";

    fn with_response(
        timeout: Duration,
        respond: impl FnOnce(TcpStream) + Send + 'static,
        test: impl FnOnce(HttpTarballFetcher),
    ) {
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = server.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = server.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("GET /skill.tar "));
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            respond(reader.into_inner());
        });
        test(HttpTarballFetcher::for_loopback(address, timeout));
        server.join().unwrap();
    }

    fn ok(mut stream: TcpStream) {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\ntar")
            .unwrap();
    }

    #[test]
    fn downloads_from_synchronous_cli_context() {
        with_response(Duration::from_secs(5), ok, |fetcher| {
            assert_eq!(fetcher.fetch(HTTPS_SOURCE).unwrap(), b"tar");
        });
    }

    #[tokio::test]
    async fn downloads_from_a_tokio_blocking_task() {
        tokio::task::spawn_blocking(|| {
            with_response(Duration::from_secs(5), ok, |fetcher| {
                assert_eq!(fetcher.fetch(HTTPS_SOURCE).unwrap(), b"tar");
            });
        })
        .await
        .unwrap();
    }

    #[test]
    fn install_rejects_a_download_with_the_wrong_sha256() {
        with_response(Duration::from_secs(5), ok, |fetcher| {
            use arbitrate_state::skillmgr::{
                InstallOptions, SkillMgrError, SourceType, StageOptions, install,
            };
            let temp = TestDir::new();
            let installed = temp.0.join("skills");
            let result = install(&InstallOptions {
                stage: StageOptions {
                    source: HTTPS_SOURCE.into(),
                    source_type: SourceType::Https,
                    name: None,
                    subpath: None,
                    sha256: Some("0".repeat(64)),
                    tarball_fetcher: Some(std::sync::Arc::new(fetcher)),
                    git_fetcher: None,
                },
                project: false,
                project_dir: None,
                user_dir: Some(installed.clone()),
                force: false,
                now: None,
                preserve_installed_at: None,
            });
            assert!(
                matches!(result, Err(SkillMgrError::ChecksumMismatch { .. })),
                "{result:?}"
            );
            assert!(!installed.exists());
        });
    }

    #[test]
    fn https_transport_rejects_plaintext_and_credentials() {
        let fetcher = HttpTarballFetcher::default();
        for url in [
            "http://127.0.0.1/skill.tar",
            "https://user@127.0.0.1/skill.tar",
            "https://user:secret@127.0.0.1/skill.tar",
        ] {
            assert!(
                fetcher
                    .fetch(url)
                    .unwrap_err()
                    .message()
                    .contains("credential-free HTTPS")
            );
        }
    }

    #[test]
    fn rejects_non_200_responses() {
        with_response(
            Duration::from_secs(5),
            |mut stream| {
                stream
                    .write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 0\r\n\r\n")
                    .unwrap()
            },
            |fetcher| {
                assert!(
                    fetcher
                        .fetch(HTTPS_SOURCE)
                        .unwrap_err()
                        .message()
                        .contains("206")
                )
            },
        );
    }

    #[test]
    fn rejects_redirect_to_an_unapproved_destination() {
        with_response(
            Duration::from_secs(5),
            |mut stream| {
                stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://192.0.2.1/skill.tar\r\nContent-Length: 0\r\n\r\n").unwrap()
            },
            |fetcher| {
                assert!(
                    fetcher
                        .fetch(HTTPS_SOURCE)
                        .unwrap_err()
                        .message()
                        .contains("redirect")
                )
            },
        );
    }

    #[test]
    fn rejects_oversized_stream_without_a_content_length() {
        with_response(
            Duration::from_secs(15),
            |mut stream| {
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                    .unwrap();
                let chunk = vec![0; 64 * 1024];
                for _ in 0..513 {
                    if stream.write_all(b"10000\r\n").is_err()
                        || stream.write_all(&chunk).is_err()
                        || stream.write_all(b"\r\n").is_err()
                    {
                        return;
                    }
                }
                let _ = stream.write_all(b"0\r\n\r\n");
            },
            |fetcher| {
                assert!(
                    fetcher
                        .fetch(HTTPS_SOURCE)
                        .unwrap_err()
                        .message()
                        .contains("32 MiB")
                )
            },
        );
    }

    #[test]
    fn times_out_body_download_and_closes_connection() {
        with_response(
            Duration::from_millis(500),
            |mut stream| {
                use std::io::Read;
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nt")
                    .unwrap();
                assert_eq!(stream.read(&mut [0]).unwrap(), 0);
            },
            |fetcher| {
                assert!(
                    fetcher
                        .fetch(HTTPS_SOURCE)
                        .unwrap_err()
                        .message()
                        .contains("timed out")
                )
            },
        );
    }

    #[test]
    fn rejects_git_option_injection_and_empty_refs() {
        for url in [
            "--upload-pack=x",
            "file:///unused#",
            "file:///unused#--evil",
        ] {
            let error = GitSubprocessFetcher
                .fetch_repo(&GitFetchRequest {
                    url: url.into(),
                    subpath: None,
                    dest_dir: std::env::temp_dir(),
                })
                .unwrap_err();
            assert!(error.message().contains("invalid git source"), "{error}");
        }
    }

    #[test]
    fn clones_non_default_branch_and_tag() {
        use std::fs;
        use std::process::Command;

        if Command::new("git").arg("--version").output().is_err() {
            eprintln!("git is unavailable; skipping repository fixture");
            return;
        }
        let temp = TestDir::new();
        let root = &temp.0;
        let work = root.join("work");
        let bare = root.join("origin.git");
        fs::create_dir(&work).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&work)
                .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
                .args(args)
                .env("GIT_AUTHOR_NAME", "fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
                .env("GIT_COMMITTER_NAME", "fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        fs::write(work.join("SKILL.md"), b"tagged content").unwrap();
        git(&["add", "SKILL.md"]);
        git(&["commit", "-qm", "first"]);
        git(&["tag", "v1"]);
        let tagged = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-qb", "feature"]);
        fs::write(work.join("SKILL.md"), b"branch content").unwrap();
        git(&["commit", "-qam", "second"]);
        let feature = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "main"]);
        git(&["clone", "--bare", "-q", ".", bare.to_str().unwrap()]);
        let source = reqwest::Url::from_file_path(&bare).unwrap();

        for (reference, expected, content) in [
            ("v1", tagged, b"tagged content"),
            ("feature", feature, b"branch content"),
        ] {
            let dest = root.join(reference);
            let result = GitSubprocessFetcher
                .fetch_repo(&GitFetchRequest {
                    url: format!("{source}#{reference}"),
                    subpath: None,
                    dest_dir: dest.clone(),
                })
                .unwrap();
            assert_eq!(result.resolved_commit, expected);
            assert_eq!(result.checkout_dir, dest);
            assert_eq!(fs::read(dest.join("SKILL.md")).unwrap(), content);
        }
    }

    #[test]
    fn split_git_source_uses_first_hash_and_rejects_surrounding_whitespace() {
        assert_eq!(
            split_git_source("https://example.com/repo.git#feat#1").unwrap(),
            ("https://example.com/repo.git", Some("feat#1"))
        );
        assert_eq!(
            split_git_source("https://example.com/repo.git").unwrap(),
            ("https://example.com/repo.git", None)
        );
        for bad in [
            "https://example.com/repo.git#",
            "https://example.com/repo.git# v1",
            "https://example.com/repo.git#v1 ",
            " https://example.com/repo.git",
            "--upload-pack=x",
            "https://example.com/repo.git#--flag",
        ] {
            assert!(split_git_source(bad).is_err(), "{bad:?} must fail");
        }
    }

    struct TestDir(std::path::PathBuf);

    impl TestDir {
        fn new() -> Self {
            let id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path =
                std::env::temp_dir().join(format!("arbitrate-fetch-{}-{id}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
