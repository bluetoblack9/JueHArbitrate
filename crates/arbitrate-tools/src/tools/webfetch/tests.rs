use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use reqwest::header::HeaderValue;

use crate::cancel::CancelSource;
use crate::permission::{Policy, Preference};

use super::*;

struct Chunks(VecDeque<Vec<u8>>);
impl ChunkRead for Chunks {
    async fn chunk(&mut self) -> Result<Option<impl AsRef<[u8]> + Send>, Failure> {
        Ok(self.0.pop_front())
    }
}

#[derive(Default)]
struct Script {
    resolved: Mutex<Vec<(String, u16)>>,
    calls: Mutex<Vec<(String, Vec<SocketAddr>)>>,
    resolutions: Mutex<VecDeque<Vec<SocketAddr>>>,
    responses: Mutex<VecDeque<Response<Chunks>>>,
}

impl Transport for Script {
    type Body = Chunks;

    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, Failure> {
        self.resolved.lock().unwrap().push((host.into(), port));
        Ok(self
            .resolutions
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected DNS"))
    }

    async fn get(
        &self,
        target: &Destination,
        addresses: &[SocketAddr],
    ) -> Result<Response<Chunks>, Failure> {
        self.calls
            .lock()
            .unwrap()
            .push((target.url.as_str().into(), addresses.into()));
        Ok(self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected GET"))
    }
}

fn response(
    status: StatusCode,
    headers: &[(header::HeaderName, &'static str)],
    body: Vec<Vec<u8>>,
) -> Response<Chunks> {
    Response {
        status,
        headers: headers
            .iter()
            .map(|(name, value)| (name.clone(), HeaderValue::from_static(value)))
            .collect(),
        body: Chunks(body.into()),
    }
}

fn plain(bytes: Vec<u8>) -> Response<Chunks> {
    response(
        StatusCode::OK,
        &[(header::CONTENT_TYPE, "text/plain")],
        vec![bytes],
    )
}

fn script(resolutions: &[&[&str]], responses: Vec<Response<Chunks>>) -> Script {
    Script {
        resolutions: Mutex::new(
            resolutions
                .iter()
                .map(|addresses| {
                    addresses
                        .iter()
                        .map(|address| address.parse().unwrap())
                        .collect()
                })
                .collect(),
        ),
        responses: Mutex::new(responses.into()),
        ..Script::default()
    }
}

fn fetcher() -> WebFetch {
    WebFetch::new(WebFetchOptions::default())
}

fn context() -> Arc<Policy> {
    Arc::new(Policy::new(std::env::current_dir().unwrap(), Preference::Yolo).unwrap())
}

#[tokio::test]
async fn rejects_disallowed_destination_before_transport() {
    for answers in [
        &[][..],
        &["8.8.8.8:443", "127.0.0.1:443"][..],
        &["8.8.8.8:443", "[::ffff:8.8.8.8]:443"][..],
        &["[fe80::1]:443"][..],
        &["100.100.0.1:443"][..],
        &["8.8.8.8:80"][..],
    ] {
        let transport = script(&[answers], vec![]);
        let error = fetcher()
            .fetch(&transport, "https://rebinding.test", 1024)
            .await
            .unwrap_err();
        assert_eq!(error.category, "blocked target");
        assert!(transport.calls.lock().unwrap().is_empty());
        assert_eq!(
            *transport.resolved.lock().unwrap(),
            [("rebinding.test".into(), 443)]
        );
    }

    let changed = script(
        &[&["127.0.0.1:443"]],
        vec![response(
            StatusCode::FOUND,
            &[(header::LOCATION, "https://blocked.test/second")],
            vec![],
        )],
    );
    let error = fetcher()
        .fetch(&changed, "https://8.8.8.8/first", 1024)
        .await
        .unwrap_err();
    assert_eq!(error.category, "blocked target");
    assert_eq!(
        *changed.calls.lock().unwrap(),
        [(
            "https://8.8.8.8/first".into(),
            vec!["8.8.8.8:443".parse().unwrap()]
        )]
    );
    assert_eq!(
        *changed.resolved.lock().unwrap(),
        [("blocked.test".into(), 443)]
    );
}

#[tokio::test]
async fn pins_each_approved_hop_and_keeps_hostname() {
    let transport = script(
        &[&["8.8.8.8:443"], &["1.1.1.1:8443"], &["9.9.9.9:8443"]],
        vec![
            response(
                StatusCode::FOUND,
                &[(header::LOCATION, "https://next.test:8443/step")],
                vec![],
            ),
            response(
                StatusCode::TEMPORARY_REDIRECT,
                &[(header::LOCATION, "/finish")],
                vec![],
            ),
            plain(b"Success".to_vec()),
        ],
    );
    let result = fetcher()
        .fetch(&transport, "https://start.test/first", 1024)
        .await
        .unwrap();
    assert!(
        result.contains("URL: https://start.test/first\nFinal URL: https://next.test:8443/finish")
    );
    assert!(result.ends_with("Success"));
    assert_eq!(
        *transport.resolved.lock().unwrap(),
        [
            ("start.test".into(), 443),
            ("next.test".into(), 8443),
            ("next.test".into(), 8443),
        ]
    );
    assert_eq!(
        *transport.calls.lock().unwrap(),
        [
            (
                "https://start.test/first".into(),
                vec!["8.8.8.8:443".parse().unwrap()]
            ),
            (
                "https://next.test:8443/step".into(),
                vec!["1.1.1.1:8443".parse().unwrap()]
            ),
            (
                "https://next.test:8443/finish".into(),
                vec!["9.9.9.9:8443".parse().unwrap()]
            ),
        ]
    );
}

#[tokio::test]
async fn limits_redirects_and_does_not_send_credentials() {
    let redirects = || {
        (0..6)
            .map(|_| response(StatusCode::FOUND, &[(header::LOCATION, "/another")], vec![]))
            .collect()
    };
    let transport = script(&[], redirects());
    let error = fetcher()
        .fetch(&transport, "https://8.8.8.8", 1024)
        .await
        .unwrap_err();
    assert!(error.detail.contains("redirect limit"));
    assert_eq!(transport.calls.lock().unwrap().len(), 6);

    let transport = script(
        &[],
        vec![response(
            StatusCode::FOUND,
            &[(header::LOCATION, "https://user:secret@8.8.8.8")],
            vec![],
        )],
    );
    let error = fetcher()
        .fetch(&transport, "https://8.8.8.8", 1024)
        .await
        .unwrap_err();
    assert_eq!(error.category, "invalid url");
    assert_eq!(transport.calls.lock().unwrap().len(), 1);
    assert!(!error.render().contains("secret"));
}

#[tokio::test]
async fn response_bounds_and_mime() {
    let exact = "ä".repeat(512);
    let partial = "a".repeat(1023) + "世";
    let transport = script(
        &[],
        vec![
            plain(exact.clone().into_bytes()),
            plain(partial.into_bytes()),
            response(StatusCode::OK, &[], vec![]),
            response(
                StatusCode::OK,
                &[(header::CONTENT_TYPE, "application/octet-stream")],
                vec![],
            ),
            response(
                StatusCode::NOT_FOUND,
                &[(header::CONTENT_TYPE, "text/plain")],
                vec![b'x'; 500].chunks(101).map(<[u8]>::to_vec).collect(),
            ),
        ],
    );
    let url = "https://8.8.8.8";
    let complete = fetcher().fetch(&transport, url, 1024).await.unwrap();
    assert!(!complete.contains("truncated"));
    assert_eq!(complete.split_once("\n\n").unwrap().1, exact);
    let limited = fetcher().fetch(&transport, url, 1024).await.unwrap();
    assert!(limited.contains("truncated at 1024"));
    assert_eq!(limited.split_once("\n\n").unwrap().1, "a".repeat(1023));
    for _ in 0..2 {
        let error = fetcher().fetch(&transport, url, 1024).await.unwrap_err();
        assert_eq!(error.category, "blocked target");
    }
    let error = fetcher().fetch(&transport, url, 1024).await.unwrap_err();
    assert_eq!(error.category, "http error");
    assert!(error.detail.contains("404 Not Found"));
    assert_eq!(
        error.detail.split_once("Body snippet: ").unwrap().1.len(),
        ERROR_LIMIT
    );
}

fn gzipped(bytes: &[u8]) -> Vec<u8> {
    use flate2::{Compression, write::GzEncoder};
    let mut data = GzEncoder::new(Vec::new(), Compression::default());
    data.write_all(bytes).unwrap();
    data.finish().unwrap()
}

#[tokio::test]
async fn gzip_uses_decoded_byte_limit() {
    let html = "<p>Hello</p>".repeat(300);
    let exact = "ä".repeat(512);
    let zipped = |text: &str| {
        response(
            StatusCode::OK,
            &[
                (header::CONTENT_TYPE, "text/plain"),
                (header::CONTENT_ENCODING, "gzip"),
            ],
            gzipped(text.as_bytes())
                .chunks(7)
                .map(<[u8]>::to_vec)
                .collect(),
        )
    };
    let transport = script(&[], vec![zipped(&html), zipped(&exact)]);
    let limited = fetcher()
        .fetch(&transport, "https://8.8.8.8", 1024)
        .await
        .unwrap();
    assert!(limited.contains("truncated at 1024"));
    assert_eq!(limited.split_once("\n\n").unwrap().1.len(), 1024);
    let no_truncation = fetcher()
        .fetch(&transport, "https://8.8.8.8", 1024)
        .await
        .unwrap();
    assert!(!no_truncation.contains("truncated"));
    assert!(no_truncation.ends_with(&exact));

    // Concatenated gzip members can consume substantial encoded input with no
    // decoded output. Each comment stays within flate2's per-header bound.
    let member = flate2::GzBuilder::new()
        .comment("x".repeat(50_000))
        .write(Vec::new(), flate2::Compression::default())
        .finish()
        .unwrap();
    let no_output = member.repeat(ENCODED_LIMIT / member.len() + 1);
    let transport = script(
        &[],
        vec![response(
            StatusCode::OK,
            &[
                (header::CONTENT_TYPE, "text/plain"),
                (header::CONTENT_ENCODING, "gzip"),
            ],
            no_output.chunks(16 * 1024).map(<[u8]>::to_vec).collect(),
        )],
    );
    let error = fetcher()
        .fetch(&transport, "https://8.8.8.8", 1024)
        .await
        .unwrap_err();
    assert!(error.detail.contains("encoded body limit"), "{error:?}");
}

#[tokio::test]
async fn renders_text_without_hidden_elements() {
    let html = "<!doctype html><h1>Plan &nearr; Review</h1><!-- omit -->
        <script>data <p>hidden</p></script><style>.hidden {}</style>
        <p>A <em>test</em> &#x1F33F;&nbsp; &amp; more.</p><template><div>secret</div></template>
        <iframe>frame fallback</iframe><p>The end.</p>";
    let transport = script(
        &[],
        vec![response(
            StatusCode::OK,
            &[(header::CONTENT_TYPE, "Application/XHTML+XML; charset=UTF-8")],
            vec![html.as_bytes().to_vec()],
        )],
    );
    let output = fetcher()
        .fetch(&transport, "https://8.8.8.8", 1024)
        .await
        .unwrap();
    assert_eq!(
        output.split_once("\n\n").unwrap().1,
        "Plan ↗ Review\n\nA test 🌿 & more.\n\nThe end."
    );
}

#[tokio::test]
async fn cancel_stops_pending_io() {
    struct Stalled(Mutex<Option<tokio::sync::oneshot::Sender<()>>>);
    impl Transport for Stalled {
        type Body = Chunks;
        async fn resolve(&self, _: &str, _: u16) -> Result<Vec<SocketAddr>, Failure> {
            panic!("literal requires no lookup");
        }
        async fn get(
            &self,
            _: &Destination,
            _: &[SocketAddr],
        ) -> Result<Response<Chunks>, Failure> {
            if let Some(began) = self.0.lock().unwrap().take() {
                began.send(()).unwrap();
            }
            std::future::pending().await
        }
    }
    let (started, pending) = tokio::sync::oneshot::channel();
    let transport = Stalled(Mutex::new(Some(started)));
    let (source, signal) = CancelSource::new();
    let ctx = ExecContext::with_cancel(context(), signal);
    let fetcher = fetcher();
    let (result, ()) = tokio::join!(
        fetcher.execute_request(
            &ctx,
            &transport,
            "https://8.8.8.8",
            1024,
            Duration::from_secs(1)
        ),
        async {
            pending.await.unwrap();
            source.cancel();
        },
    );
    assert!(result.unwrap_err().is_cancelled());
    let timed_out = fetcher
        .execute_request(
            &ExecContext::new(context()),
            &transport,
            "https://8.8.8.8",
            1024,
            Duration::from_millis(1),
        )
        .await
        .unwrap();
    assert!(timed_out.starts_with("[webfetch: timeout]"));
}

#[allow(dead_code)]
#[path = "../../../../../tests/support/mock_http.rs"]
mod mock_http;

#[tokio::test]
async fn request_does_not_use_environment_proxy() {
    const FIXTURE: &str = "ARBITRATE_WEBFETCH_TEST_LISTENER";
    if let Some(address) = std::env::var_os(FIXTURE) {
        let address: SocketAddr = address.to_str().unwrap().parse().unwrap();
        let fetcher = WebFetch::new(WebFetchOptions {
            allow_http: true,
            allowed_ports: Some(vec![address.port()]),
        });
        let target = validate(
            parse_url(&format!("http://docs.invalid:{}/guide", address.port())).unwrap(),
            &fetcher.options,
        )
        .unwrap();
        let response = HttpTransport.get(&target, &[address]).await.unwrap();
        let result = render_response(response, &target.url, &target.url, 1024)
            .await
            .unwrap();
        assert!(result.ends_with("fixture text"));
        return;
    }
    let listener = mock_http::MockHttp::start(vec![mock_http::Reply::Bytes {
        content_type: "text/plain".into(),
        body: b"fixture text".to_vec(),
    }]);
    let proxy = mock_http::MockHttp::start(vec![]);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tools::webfetch::tests::request_does_not_use_environment_proxy",
        ])
        .env(FIXTURE, listener.addr.to_string())
        .env("HTTP_PROXY", format!("http://{}", proxy.addr))
        .env("http_proxy", format!("http://{}", proxy.addr))
        .env("NO_PROXY", "")
        .env("no_proxy", "")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(proxy.requests.lock().unwrap().is_empty());
    let requests = listener.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/guide");
    assert!(request.headers.iter().any(|(key, value)| key == "host"
        && value == format!("docs.invalid:{}", listener.addr.port()).as_bytes()));
    assert!(
        request
            .headers
            .iter()
            .any(|(key, value)| key == "accept-encoding" && value == b"gzip")
    );
}

#[tokio::test]
async fn production_tls_uses_the_original_server_name() {
    use tokio::io::AsyncReadExt;

    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let name = "docs.invalid";
    let options = WebFetchOptions {
        allow_http: false,
        allowed_ports: Some(vec![addr.port()]),
    };
    let target = validate(
        parse_url(&format!("https://{name}:{}/", addr.port())).unwrap(),
        &options,
    )
    .unwrap();
    let server_name = tokio::spawn(async move {
        let (mut client, _) = server.accept().await.unwrap();
        let mut header = [0; 5];
        client.read_exact(&mut header).await.unwrap();
        assert_eq!(header[0], 22);
        let length = u16::from_be_bytes([header[3], header[4]]) as usize;
        let mut handshake = vec![0; length];
        client.read_exact(&mut handshake).await.unwrap();
        assert!(
            handshake
                .windows(name.len())
                .any(|bytes| bytes == name.as_bytes())
        );
    });
    let transaction = async {
        assert!(HttpTransport.get(&target, &[addr]).await.is_err());
        server_name.await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(2), transaction)
        .await
        .unwrap();
}

#[tokio::test]
async fn cancelling_a_pending_response_closes_the_production_connection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct Loopback {
        address: SocketAddr,
        headers_received: tokio::sync::Notify,
    }

    impl Transport for Loopback {
        type Body = reqwest::Response;

        async fn resolve(&self, _: &str, port: u16) -> Result<Vec<SocketAddr>, Failure> {
            Ok(vec![SocketAddr::from(([8, 8, 8, 8], port))])
        }

        async fn get(
            &self,
            target: &Destination,
            _: &[SocketAddr],
        ) -> Result<Response<Self::Body>, Failure> {
            let response = HttpTransport.get(target, &[self.address]).await?;
            self.headers_received.notify_one();
            Ok(response)
        }
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let transport = Loopback {
        address,
        headers_received: tokio::sync::Notify::new(),
    };
    let server = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 1024\r\n\r\npartial")
            .await
            .unwrap();
        let mut remaining = [0; 1];
        assert_eq!(stream.read(&mut remaining).await.unwrap(), 0);
    };
    let (source, signal) = CancelSource::new();
    let ctx = ExecContext::with_cancel(context(), signal);
    let fetcher = WebFetch::new(WebFetchOptions {
        allow_http: true,
        allowed_ports: Some(vec![address.port()]),
    });
    let url = format!("http://docs.invalid:{}/guide", address.port());
    let transaction = async {
        let (result, (), ()) = tokio::join!(
            fetcher.execute_request(&ctx, &transport, &url, 1024, REQUEST_TIMEOUT),
            async {
                transport.headers_received.notified().await;
                source.cancel();
            },
            server,
        );
        assert!(result.unwrap_err().is_cancelled());
    };
    tokio::time::timeout(Duration::from_secs(5), transaction)
        .await
        .unwrap();
}
