//! HTTP/1 transport for the embedded, single-page Web frontend.
use arbitrate_core::paths::Paths;
use arbitrate_state::subagents::SubagentStore;
use arbitrate_tools::cancel::CancelSignal;
use http::{HeaderMap, Method, Request, Response, StatusCode, Uri, header};
use http_body_util::{BodyExt, Full, combinators::UnsyncBoxBody};
use hyper::{
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    future::Future,
    io::Write,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{
    net::TcpListener,
    sync::{OnceCell, mpsc, watch},
    task::JoinSet,
};

use super::{
    Binding, BindingStore, BindingStoreError, BoxFuture, ConvID, Frontend, FrontendError, Inbound,
    Reply, RunEvent, StreamSender,
    web_auth::{self, Credential},
    web_rpc, web_static,
    web_stream::{Streams, WebPush},
    web_subagents,
    web_topic::Topics,
};
use crate::rpc::Registry;

pub const DEFAULT_WEB_ADDR: &str = "127.0.0.1:8790";

/// Unspecified paths use the current Rust data root. An empty address uses DEFAULT_WEB_ADDR.
#[derive(Default)]
pub struct WebConfig {
    pub addr: String,
    pub paths: Option<Paths>,
    pub token_path: Option<PathBuf>,
    pub store_path: Option<PathBuf>,
    pub banner: Option<Arc<Mutex<Box<dyn Write + Send>>>>,
}

type VoiceHandler =
    Box<dyn Fn(Request<Incoming>) -> BoxFuture<'static, (StatusCode, Value)> + Send + Sync>;
type WireBody = UnsyncBoxBody<Bytes, Infallible>;
type Failure = (StatusCode, String);
type ResultHttp<T> = Result<T, Failure>;

struct Setup {
    config: WebConfig,
    registry: Registry,
    voice: Option<VoiceHandler>,
    started: AtomicBool,
    token: OnceCell<Result<String, String>>,
    ready: watch::Sender<Option<SocketAddr>>,
}

pub struct WebFrontend {
    setup: Arc<Setup>,
    streams: Arc<Streams>,
}

impl WebFrontend {
    pub fn new(mut config: WebConfig) -> Self {
        if config.addr.is_empty() {
            config.addr = DEFAULT_WEB_ADDR.into();
        }
        Self {
            setup: Arc::new(Setup {
                config,
                registry: Registry::new(),
                voice: None,
                started: AtomicBool::new(false),
                token: OnceCell::new(),
                ready: watch::channel(None).0,
            }),
            streams: Arc::new(Streams::new(WebPush::default())),
        }
    }

    fn configuring(&mut self) -> Result<&mut Setup, FrontendError> {
        Arc::get_mut(&mut self.setup)
            .filter(|setup| !setup.started.load(Ordering::Acquire))
            .ok_or_else(|| FrontendError("web: configure before sharing or starting".into()))
    }

    /// Initially empty. Register asset methods before sharing the frontend.
    pub fn rpc_registry_mut(&mut self) -> Result<&mut Registry, FrontendError> {
        Ok(&mut self.configuring()?.registry)
    }

    /// Attach once, before running. The handler owns device, event and audio validation.
    pub fn mount_voice<F, Fut>(&mut self, handler: F) -> Result<(), FrontendError>
    where
        F: Fn(Request<Incoming>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = (StatusCode, Value)> + Send + 'static,
    {
        let setup = self.configuring()?;
        if setup.voice.is_some() {
            return Err("web: /voice already mounted".into());
        }
        setup.voice = Some(Box::new(move |req| Box::pin(handler(req))));
        Ok(())
    }

    pub fn push_handle(&self) -> WebPush {
        self.streams.push.clone()
    }

    /// Wait for a live listener. Race this with the run result to catch startup errors.
    pub async fn listening_addr(&self) -> SocketAddr {
        let mut ready = self.setup.ready.subscribe();
        let value = ready
            .wait_for(Option::is_some)
            .await
            .expect("frontend still owns sender");
        value.expect("bound address")
    }

    /// Resolve the web conversation for a message, a subscription or a voice upload.
    pub fn conversation<B>(req: &Request<B>) -> Result<ConvID, String> {
        let native = match req.headers().get("x-seek-conversation") {
            Some(h) if !h.is_empty() => h
                .to_str()
                .map_err(|_| "invalid X-Seek-Conversation")?
                .to_owned(),
            _ => query(req.uri(), "conv"),
        };
        let native = if native.is_empty() {
            "default"
        } else {
            &native
        };
        if !Self::valid_native(native) {
            return Err(format!(
                "invalid X-Seek-Conversation value {:?}: expected 1–64 chars of [A-Za-z0-9._-]",
                native.chars().take(32).collect::<String>()
            ));
        }
        Ok(ConvID::new("web", native).expect("validated web identity"))
    }
    pub fn valid_native(value: &str) -> bool {
        (1..=64).contains(&value.len())
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    }

    /// Validate the effective listener address before starting a mixed plane.
    pub fn parse_addr(addr: &str) -> Result<SocketAddr, FrontendError> {
        web_auth::check_addr(addr)?;
        // Never pass a malformed host to the resolver. Only localhost is a name.
        let addr = if let Some((host, port)) = addr.rsplit_once(':')
            && host.eq_ignore_ascii_case("localhost")
        {
            format!("127.0.0.1:{port}")
        } else {
            addr.to_owned()
        };
        let address = addr
            .parse::<SocketAddr>()
            .map_err(|e| format!("web: listen {}: {e}", addr))?;
        web_auth::check_addr(&address.to_string())?;
        Ok(address)
    }

    async fn listen(
        &self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<Inbound>,
    ) -> Result<(), FrontendError> {
        let setup = &self.setup;
        setup.started.store(true, Ordering::Release);
        let cfg = &setup.config;
        let address = Self::parse_addr(&cfg.addr)?;
        let paths = match &cfg.paths {
            Some(p) => Paths::from_root(p.root()),
            None => Paths::resolve().map_err(|e| format!("web: resolve serve dir: {e}"))?,
        };
        let path = cfg
            .token_path
            .clone()
            .unwrap_or_else(|| paths.serve_web_token());
        let token = setup
            .token
            .get_or_init(|| async move {
                tokio::task::spawn_blocking(move || web_auth::load_token(&path))
                    .await
                    .map_err(|e| e.to_string())?
            })
            .await
            .clone()?;
        let listener = TcpListener::bind(address)
            .await
            .map_err(|e| format!("web: listen {}: {e}", cfg.addr))?;
        let bound = listener
            .local_addr()
            .map_err(|e| format!("web: bound address: {e}"))?;
        let state = Arc::new(Server {
            setup: setup.clone(),
            bindings: Arc::new(BindingStore::open_at(
                cfg.store_path
                    .clone()
                    .unwrap_or_else(|| paths.serve_bindings()),
            )),
            paths,
            token,
            inbound,
            push: self.push_handle(),
            topics: Topics::default(),
            cancel: cancel.clone(),
        });
        let line = format!(
            "web: up: http://{}/?token={}\n",
            cfg.addr,
            encode_query(&state.token)
        );
        if let Some(w) = &cfg.banner {
            let _ = w
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .write_all(line.as_bytes());
        } else {
            eprint!("{line}");
        }
        setup.ready.send_replace(Some(bound));
        let mut connections = JoinSet::new();
        let result = loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break Ok(()),
                Some(_) = connections.join_next(), if !connections.is_empty() => {},
                accept = listener.accept() => {
                    let (socket, _) = match accept {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == std::io::ErrorKind::ConnectionAborted => continue,
                        Err(e) => break Err(FrontendError(format!("web: accept: {e}"))),
                    };
                    connections.spawn(state.clone().serve_client(socket));
                }
            }
        };
        drop(listener);
        setup.ready.send_replace(None);
        connections.shutdown().await;
        state.topics.shutdown().await;
        result
    }
}

impl Frontend for WebFrontend {
    fn name(&self) -> &str {
        "web"
    }
    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<Inbound>,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(self.listen(cancel, inbound))
    }
    fn send<'a>(
        &'a self,
        _: CancelSignal,
        conv: &'a ConvID,
        reply: Reply,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            self.streams.finish(conv, &reply.text);
            Ok(())
        })
    }
    fn stream_sender(&self) -> Option<Arc<dyn StreamSender>> {
        Some(self.streams.clone())
    }
    fn for_run(&self) -> Option<Arc<dyn Frontend>> {
        Some(Arc::new(Self {
            setup: self.setup.clone(),
            streams: Arc::new(Streams::new(self.push_handle())),
        }))
    }
}
impl StreamSender for WebFrontend {
    fn send_stream<'a>(
        &'a self,
        cancel: CancelSignal,
        conv: &'a ConvID,
        event: RunEvent,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        self.streams.send_stream(cancel, conv, event)
    }
}

struct Server {
    setup: Arc<Setup>,
    paths: Paths,
    bindings: Arc<BindingStore>,
    token: String,
    inbound: mpsc::Sender<Inbound>,
    cancel: CancelSignal,
    push: WebPush,
    topics: Topics,
}

// Generated tokens are hex, but an existing token can include query delimiters.
fn encode_query(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            write!(&mut out, "%{byte:02X}").expect("write to String");
        }
    }
    out
}

fn decode_query(value: &str) -> Option<String> {
    let mut buf = Vec::with_capacity(value.len());
    let mut chars = value.bytes();
    while let Some(c) = chars.next() {
        buf.push(match c {
            b'+' => b' ',
            b'%' => {
                let high = char::from(chars.next()?).to_digit(16)?;
                let low = char::from(chars.next()?).to_digit(16)?;
                (high * 16 + low) as u8
            }
            c => c,
        });
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn query(uri: &Uri, name: &str) -> String {
    uri.query()
        .unwrap_or_default()
        .split('&')
        .filter(|item| !item.contains(';'))
        .find_map(|item| {
            let (k, v) = item.split_once('=').unwrap_or((item, ""));
            if decode_query(k)? == name {
                decode_query(v)
            } else {
                None
            }
        })
        .unwrap_or_default()
}

fn bad(error: String) -> Failure {
    (StatusCode::BAD_REQUEST, error)
}
fn internal(error: impl ToString) -> Failure {
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}
fn field<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

fn json_response(status: StatusCode, value: Value) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(value.to_string().into_bytes())
        .unwrap()
}
fn error((status, message): Failure) -> Response<Vec<u8>> {
    json_response(status, json!({"error":message}))
}
fn check_method(method: &Method, expected: Method) -> ResultHttp<()> {
    if method == expected {
        Ok(())
    } else {
        Err((StatusCode::METHOD_NOT_ALLOWED, format!("{expected} only")))
    }
}

enum Output {
    Plain(Response<Vec<u8>>),
    Stream(super::web_stream::EventBody),
}

impl Server {
    async fn serve_client(self: Arc<Self>, socket: tokio::net::TcpStream) {
        let service = service_fn(move |request| {
            let server = self.clone();
            async move { Ok::<_, Infallible>(server.respond(request).await) }
        });
        // A reset or malformed request affects this connection only.
        let _ = http1::Builder::new()
            .serve_connection(TokioIo::new(socket), service)
            .await;
    }

    async fn respond(&self, req: Request<Incoming>) -> Response<WireBody> {
        let headers = req.headers();
        let host = field(headers, "host");
        if !web_auth::host_allowed(host)
            || headers.get_all(header::HOST).iter().count() != 1
            || req
                .uri()
                .authority()
                .is_some_and(|v| !v.as_str().eq_ignore_ascii_case(host))
        {
            return error((StatusCode::FORBIDDEN, "host not allowed".into())).map(full);
        }
        let encoding = field(headers, "accept-encoding").to_owned();
        let head = req.method() == Method::HEAD;
        let mut response = match self.route(req).await {
            Err(err) => error(err),
            Ok(Output::Plain(resp)) => resp,
            Ok(Output::Stream(body)) => {
                let mut stream = Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .header(header::CACHE_CONTROL, "no-cache")
                    .header("x-accel-buffering", "no")
                    .body(body.boxed_unsync())
                    .unwrap();
                web_static::prepare_headers(stream.headers_mut(), &encoding, head);
                return stream;
            }
        };
        let mut bytes = std::mem::take(response.body_mut());
        web_static::decorate(response.headers_mut(), &mut bytes, &encoding, head);
        response.map(|_| full(bytes))
    }

    async fn route(&self, req: Request<Incoming>) -> ResultHttp<Output> {
        let path = req.uri().path();
        let token = query(req.uri(), "token");
        let credential = web_auth::auth(req.headers(), &token, &self.token);
        match path {
            "/" => {
                let page = if !token.is_empty() && credential == Some(Credential::Param) {
                    Response::builder()
                        .status(StatusCode::SEE_OTHER)
                        .header(header::LOCATION, "/")
                        .header(
                            header::SET_COOKIE,
                            web_auth::cookie(&token, false).map_err(internal)?,
                        )
                        .body(vec![])
                        .unwrap()
                } else {
                    Response::builder()
                        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                        .body(web_static::PAGE.to_vec())
                        .unwrap()
                };
                return Ok(Output::Plain(page));
            }
            "/msg" | "/events" | "/state" | "/rpc" | "/subagents" => {}
            "/voice" if self.setup.voice.is_some() => {}
            _ => {
                return Ok(Output::Plain(
                    Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                        .body(b"404 page not found\n".to_vec())
                        .unwrap(),
                ));
            }
        }
        let cred = credential.ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                "invalid or missing token".to_owned(),
            )
        })?;
        if matches!(path, "/msg" | "/voice")
            && cred == Credential::Cookie
            && !web_auth::write_gate(req.headers(), &self.token, false)
        {
            return Err((
                StatusCode::FORBIDDEN,
                "cookie-authenticated writes need a same-origin Origin header or X-Seek-Token"
                    .into(),
            ));
        }
        if matches!(path, "/msg" | "/voice" | "/rpc") {
            check_method(req.method(), Method::POST)?;
        }
        if path == "/subagents" {
            check_method(req.method(), Method::GET)?;
        }
        if path == "/rpc" {
            return web_rpc::handle(&self.setup.registry, req.into_body())
                .await
                .map(Output::Plain);
        }
        if path == "/voice" {
            let handler = self.setup.voice.as_ref().expect("checked route");
            let (status, value) = handler(req).await;
            return Ok(Output::Plain(json_response(status, value)));
        }
        let conv = WebFrontend::conversation(&req).map_err(bad)?;
        match path {
            "/msg" => {
                let text = message(req.into_body()).await?;
                let inbound = Inbound {
                    conv,
                    text,
                    sender: "web".into(),
                    direct_at: true,
                    event_id: String::new(),
                };
                // Hyper drops this request future on disconnect, releasing the pending permit.
                let permit = tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => {
                        return Err((StatusCode::SERVICE_UNAVAILABLE, "plane stopping".into()));
                    }
                    result = self.inbound.clone().reserve_owned() => result,
                };
                permit
                    .map_err(|_| {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            "plane not running".to_owned(),
                        )
                    })?
                    .send(inbound);
                Ok(Output::Plain(json_response(
                    StatusCode::ACCEPTED,
                    json!({"ok":true}),
                )))
            }
            "/state" => {
                let snapshot = match self.binding(&conv).await? {
                    Some(b) => {
                        json!({"bound":true,"project":b.project_path,"session":b.session_id})
                    }
                    None => json!({"bound":false,"project":"","session":""}),
                };
                Ok(Output::Plain(json_response(StatusCode::OK, snapshot)))
            }
            "/subagents" => {
                let store = self.project(&conv).await?;
                let parent = query(req.uri(), "parent");
                let sub = query(req.uri(), "sub");
                let result = tokio::task::spawn_blocking(move || {
                    web_subagents::query(&store, &parent, &sub)
                })
                .await
                .map_err(internal)??;
                Ok(Output::Plain(json_response(StatusCode::OK, result)))
            }
            "/events" => {
                let topic = match query(req.uri(), "topic").as_str() {
                    "" => None,
                    "subagents" => {
                        let store = self.project(&conv).await?;
                        Some(self.topics.subscribe(store.index_path().to_owned()).await)
                    }
                    other => {
                        return Err(bad(format!(
                            "unknown topic {other:?} (only \"subagents\" exists)"
                        )));
                    }
                };
                Ok(Output::Stream(self.push.subscribe(conv, topic)))
            }
            _ => unreachable!(),
        }
    }

    async fn binding(&self, conv: &ConvID) -> ResultHttp<Option<Binding>> {
        let bindings = self.bindings.clone();
        let conv = conv.clone();
        match tokio::task::spawn_blocking(move || bindings.get(&conv))
            .await
            .map_err(internal)?
        {
            Ok(b) => Ok(Some(b)),
            Err(BindingStoreError::NotFound(_)) => Ok(None),
            Err(e) => Err(internal(e)),
        }
    }
    async fn project(&self, conv: &ConvID) -> ResultHttp<SubagentStore> {
        let b = self.binding(conv).await?.ok_or_else(|| {
            bad("conversation not bound to a project (send /bind <path> first)".into())
        })?;
        Ok(SubagentStore::new(&self.paths, b.project_path.as_ref()))
    }
}

fn full(data: Vec<u8>) -> WireBody {
    Full::new(Bytes::from(data)).boxed_unsync()
}

async fn message(mut body: Incoming) -> ResultHttp<String> {
    const LIMIT: usize = 64 * 1024;
    let mut buf = Vec::new();
    let invalid = || bad("body must be {\"text\":\"...\"}".into());
    // Frame just the first object, even if the peer keeps a chunked upload open.
    // Scan each byte once. serde below owns JSON validation and field decoding.
    let mut leading = 0;
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    'read: while let Some(frame) = body.frame().await {
        let Ok(data) = frame.map_err(|_| invalid())?.into_data() else {
            continue;
        };
        for &byte in data.iter().take(LIMIT - buf.len()) {
            buf.push(byte);
            // A message must start with an object. Preserve the empty-text
            // diagnostic for null, and reject other top-level types immediately.
            if depth == 0 && byte != b'{' {
                if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
                    leading += 1;
                    continue;
                }
                let prefix = &buf[leading..];
                if prefix.len() < 4 && b"null".starts_with(prefix) {
                    continue;
                }
                break 'read;
            }
            match byte {
                _ if escaped => escaped = false,
                b'\\' if quoted => escaped = true,
                b'"' => quoted = !quoted,
                _ if quoted => {}
                b'{' => depth += 1,
                b'}' if depth <= 1 => break 'read,
                b'}' => depth -= 1,
                _ => {}
            }
        }
        if buf.len() == LIMIT {
            break;
        }
    }
    // Decode only the first JSON value in the bounded prefix.
    let mut decoder = serde_json::Deserializer::from_slice(&buf);
    let text =
        serde::Deserializer::deserialize_any(&mut decoder, MessageText).map_err(|_| invalid())?;
    if text.trim().is_empty() {
        return Err(bad("text is empty".into()));
    }
    Ok(text)
}

// Preserve wire order when clients repeat a field with different casing.
struct MessageText;

impl<'de> serde::de::Visitor<'de> for MessageText {
    type Value = String;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a message object")
    }

    fn visit_unit<E>(self) -> Result<String, E> {
        Ok(String::new())
    }

    fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<String, M::Error> {
        let mut text = String::new();
        while let Some(key) = map.next_key::<String>()? {
            if key.eq_ignore_ascii_case("text") {
                if let Some(value) = map.next_value::<Option<String>>()? {
                    text = value;
                }
            } else {
                map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrate_tools::cancel::CancelSource;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpStream,
        time::{Duration, timeout},
    };

    #[tokio::test]
    async fn disconnect_unregisters_both_channels_before_server_shutdown() {
        let root = std::env::temp_dir().join(format!(
            "web-disconnect-{:x}",
            u64::from_ne_bytes(arbitrate_state::atomic::random_bytes_8().unwrap())
        ));
        std::fs::create_dir(&root).unwrap();
        let paths = Paths::from_root(&root);
        let bindings = BindingStore::open_at(paths.serve_bindings());
        bindings
            .put(Binding {
                conv_id: ConvID::new("web", "default").unwrap(),
                project_path: root.to_str().unwrap().into(),
                session_id: String::new(),
                yolo: false,
                updated_at: 0,
            })
            .unwrap();
        let (_source, cancel) = CancelSource::new();
        let server = Arc::new(Server {
            setup: WebFrontend::new(WebConfig::default()).setup,
            paths,
            bindings: Arc::new(bindings),
            token: "fixture-token-001".into(),
            inbound: mpsc::channel(1).0,
            cancel,
            push: WebPush::default(),
            topics: Topics::default(),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Reuse the running server and index. No global cancellation or forced body drop.
        for _ in 0..2 {
            let exercise = async {
                let mut client = BufReader::new(TcpStream::connect(addr).await.unwrap());
                let (socket, _) = listener.accept().await.unwrap();
                let connection = tokio::spawn(server.clone().serve_client(socket));
                let request = format!(
                    "GET /events?topic=subagents HTTP/1.1\r\nHost: {addr}\r\n\
                     Authorization: Bearer fixture-token-001\r\n\r\n"
                );
                client
                    .get_mut()
                    .write_all(request.as_bytes())
                    .await
                    .unwrap();
                loop {
                    let mut line = String::new();
                    assert_ne!(client.read_line(&mut line).await.unwrap(), 0);
                    if line == "retry: 3000\n" {
                        break;
                    }
                }
                assert_eq!(server.push.conversation_count(), 1);
                assert_eq!(server.topics.group_and_worker_counts(), (1, 1));
                drop(client);
                connection.await.unwrap();
                assert_eq!(server.push.conversation_count(), 0);
                while server.topics.group_and_worker_counts() != (0, 0) {
                    tokio::task::yield_now().await;
                }
            };
            timeout(Duration::from_secs(40), exercise)
                .await
                .expect("client EOF should release both registrations and stop the last follower");
        }
        server.topics.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }
}
