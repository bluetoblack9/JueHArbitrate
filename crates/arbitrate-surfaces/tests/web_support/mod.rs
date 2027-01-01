#![allow(dead_code)]
use arbitrate_core::paths::Paths;
use arbitrate_surfaces::controlplane::{Frontend, Inbound, WebConfig, WebFrontend};
use arbitrate_tools::cancel::CancelSource;
use serde_json::Value;
use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::mpsc,
    time::timeout,
};

pub const TOKEN: &str = "0123456789abcdef-fixture";
pub const BEARER: &str = "Bearer 0123456789abcdef-fixture";
pub const LIMIT: Duration = Duration::from_secs(20);

pub struct TempDir(PathBuf);
impl TempDir {
    pub fn new(tag: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "web-{tag}-{:x}",
            u64::from_ne_bytes(arbitrate_state::atomic::random_bytes_8().unwrap())
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn config(paths: &Paths) -> WebConfig {
    WebConfig {
        addr: "127.0.0.1:0".into(),
        paths: Some(Paths::from_root(paths.root())),
        banner: Some(Arc::new(Mutex::new(Box::new(std::io::sink())))),
        ..Default::default()
    }
}
pub fn frontend(paths: &Paths) -> WebFrontend {
    fs::create_dir_all(paths.serve_dir()).unwrap();
    fs::write(paths.serve_web_token(), TOKEN).unwrap();
    WebFrontend::new(config(paths))
}
pub struct Server {
    pub addr: SocketAddr,
    pub web: Arc<WebFrontend>,
    pub rx: mpsc::Receiver<Inbound>,
    cancel: CancelSource,
    task: tokio::task::JoinHandle<()>,
}
pub async fn start(paths: &Paths) -> Server {
    launch(frontend(paths)).await
}
pub async fn launch(web: WebFrontend) -> Server {
    let web = Arc::new(web);
    let fe = web.clone();
    let (cancel, signal) = CancelSource::new();
    let (tx, rx) = mpsc::channel(8);
    let mut task = tokio::spawn(async move {
        fe.run(signal, tx).await.unwrap();
    });
    let addr = tokio::select! {
        addr=timeout(LIMIT,web.listening_addr())=>addr.expect("web startup"),
        result=&mut task=>panic!("web stopped at startup: {result:?}")
    };
    Server {
        addr,
        web,
        rx,
        cancel,
        task,
    }
}
impl Server {
    pub async fn stop(self) {
        self.cancel.cancel();
        timeout(LIMIT, self.task)
            .await
            .expect("web shutdown timeout")
            .unwrap();
    }
}

pub struct Response {
    pub status: u16,
    pub headers: http::HeaderMap,
    pub body: Vec<u8>,
}
impl Response {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "HTTP {}: {e} {:?}",
                self.status,
                String::from_utf8_lossy(&self.body)
            )
        })
    }
}

async fn connect(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (Response, BufReader<TcpStream>) {
    let mut io = BufReader::new(TcpStream::connect(addr).await.unwrap());
    let mut head = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        head.push_str(&format!("Host: {addr}\r\n"));
    }
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("transfer-encoding"))
    {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    io.write_all(head.as_bytes()).await.unwrap();
    io.write_all(body).await.unwrap();
    let mut line = String::new();
    io.read_line(&mut line).await.unwrap();
    let status = line
        .split_whitespace()
        .nth(1)
        .expect("HTTP status")
        .parse()
        .unwrap();
    let mut out = Response {
        status,
        headers: http::HeaderMap::new(),
        body: Vec::new(),
    };
    loop {
        line.clear();
        assert_ne!(io.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let (k, v) = line.split_once(':').unwrap();
        out.headers.append(
            http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
            v.trim().parse().unwrap(),
        );
    }
    (out, io)
}

async fn chunk(io: &mut BufReader<TcpStream>) -> Vec<u8> {
    let mut line = String::new();
    io.read_line(&mut line).await.unwrap();
    let n = usize::from_str_radix(line.trim(), 16).expect("chunk length");
    let mut buf = vec![0; n];
    io.read_exact(&mut buf).await.unwrap();
    let mut crlf = [0; 2];
    io.read_exact(&mut crlf).await.unwrap();
    assert_eq!(&crlf, b"\r\n");
    buf
}
pub async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Response {
    timeout(LIMIT, async {
        let (mut out, mut io) = connect(addr, method, path, headers, body).await;
        if method != "HEAD" && out.status != 204 {
            if out.headers.contains_key("transfer-encoding") {
                loop {
                    let part = chunk(&mut io).await;
                    if part.is_empty() {
                        break;
                    }
                    out.body.extend(part);
                }
            } else if let Some(length) = out.headers.get("content-length") {
                out.body
                    .resize(length.to_str().unwrap().parse().unwrap(), 0);
                io.read_exact(&mut out.body).await.unwrap();
            } else {
                io.read_to_end(&mut out.body).await.unwrap();
            }
        }
        out
    })
    .await
    .expect("HTTP timeout")
}
pub struct Events {
    io: BufReader<TcpStream>,
    pending: Vec<u8>,
}
pub async fn events(addr: SocketAddr, path: &str) -> Events {
    timeout(LIMIT, async {
        let (out, io) = connect(
            addr,
            "GET",
            path,
            &[("Authorization", BEARER), ("Accept-Encoding", "gzip")],
            b"",
        )
        .await;
        assert_eq!(out.status, 200, "{path}");
        assert_eq!(out.headers["content-type"], "text/event-stream");
        assert_eq!(
            out.headers.get("vary").and_then(|h| h.to_str().ok()),
            Some("Accept-Encoding")
        );
        assert!(out.headers.contains_key("content-security-policy"));
        assert_eq!(out.headers["cache-control"], "no-cache");
        assert_eq!(out.headers["x-accel-buffering"], "no");
        assert!(!out.headers.contains_key("content-encoding"));
        assert_eq!(out.headers["transfer-encoding"], "chunked");
        let mut ev = Events {
            io,
            pending: vec![],
        };
        assert_eq!(ev.frame().await, "retry: 3000\n\n");
        ev
    })
    .await
    .expect("SSE startup")
}
impl Events {
    pub async fn frame(&mut self) -> String {
        loop {
            if let Some(i) = self.pending.windows(2).position(|w| w == b"\n\n") {
                return String::from_utf8(self.pending.drain(..i + 2).collect()).unwrap();
            }
            let data = chunk(&mut self.io).await;
            assert!(!data.is_empty(), "unexpected SSE end");
            self.pending.extend(data);
        }
    }
    pub async fn next(&mut self) -> (String, Value) {
        timeout(LIMIT, async {
            loop {
                let frame = self.frame().await;
                if frame == ": ping\n\n" {
                    continue;
                }
                let (name, rest) = match frame.strip_prefix("event: ") {
                    Some(v) => v.split_once('\n').unwrap(),
                    None => ("", frame.as_str()),
                };
                return (
                    name.into(),
                    serde_json::from_str(rest.strip_prefix("data: ").unwrap()).unwrap(),
                );
            }
        })
        .await
        .expect("SSE event timeout")
    }
}
