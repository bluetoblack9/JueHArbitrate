//! `arbitrate acp` — Agent Client Protocol stdio lane adapter, model menu,
//! event mapping, multimodal prompt builder, and optional `SEEK_ACP_LOG` trace.

use super::{
    args::Flags,
    headless::{Host, PendingResume, Warnings, preload_resume, start_acp_runtime},
    provider::{self, BuiltProvider},
    vision,
};
use arbitrate_agent::{Event, Lane, fileroute::Router, session::SessionRuntime};
use arbitrate_core::{
    config::{self, Config, EnvLookup},
    paths::Paths,
    pricing::{MODEL_GLM_53, MODEL_V41_FLASH, OPENCODE_GO_MODELS},
    types::{FilePart, ImagePart},
};
use arbitrate_llm::opencatalog;
use arbitrate_surfaces::acp::{
    headless::yolo_from_env,
    server::{
        AgentCapabilities, Backend, BoxFuture, ConfigOption, ConfigSelectOption, InitializeParams,
        InitializeResult, NewSessionParams, NewSessionResult, PromptCapabilities, PromptParams,
        PromptResult, Server, SessionUpdate, SetConfigOptionParams, SetConfigOptionResult,
        UpdateSink,
    },
    session::anchor_session,
};
use arbitrate_tools::cancel::CancelSignal;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex as StdMutex},
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader, ReadBuf},
    sync::{Mutex as AsyncMutex, mpsc},
};

/// Byte cap for ACP tool-call raw input/output payloads (16 KiB).
pub const ACP_RAW_CAP: usize = 16 << 10;

/// Environment variable enabling raw ACP protocol tracing (`<< ` / `>> `).
pub const ACP_LOG_ENV_VAR: &str = "SEEK_ACP_LOG";

/// Production `arbitrate acp` entry point using detached OS stdin and async stdout.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    base_flags: Flags,
    paths: &Paths,
    cfg: &Config,
    built: BuiltProvider,
    open_code_rows: Option<&[opencatalog::Row]>,
    host: Host,
    cancel: &CancelSignal,
) -> Result<i32, String> {
    let reader = spawn_stdin_reader().map_err(|e| format!("acp: start stdin reader: {e}"))?;
    let writer = tokio::io::stdout();
    run_io(
        reader,
        writer,
        base_flags,
        paths,
        cfg,
        built,
        open_code_rows,
        host,
        cancel,
        std::env::var(ACP_LOG_ENV_VAR).ok().as_deref(),
    )
    .await
}

/// Runs the ACP server over arbitrary async I/O streams (used directly by
/// production `run` and in-process integration tests).
#[allow(clippy::too_many_arguments)]
pub async fn run_io<R, W>(
    reader: R,
    writer: W,
    base_flags: Flags,
    paths: &Paths,
    cfg: &Config,
    built: BuiltProvider,
    open_code_rows: Option<&[opencatalog::Row]>,
    host: Host,
    cancel: &CancelSignal,
    log_path: Option<&str>,
) -> Result<i32, String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let pending_resume = preload_resume(&base_flags, paths)?;
    let initial_model = if !base_flags.model.is_empty() {
        base_flags.model.clone()
    } else if let Some(resumed) = &pending_resume
        && !resumed.model.is_empty()
    {
        resumed.model.clone()
    } else {
        built.model.to_owned()
    };

    let env_lookup = |k: &str| std::env::var(k).ok();
    let acp_yolo = yolo_from_env(env_lookup);
    let menu = acp_model_menu(
        Some(built.name),
        &initial_model,
        cfg,
        &env_lookup,
        open_code_rows,
    );

    let cfg_owned = cfg.clone();
    let endpoint = host.endpoint.clone();
    let lane_for: LaneBuilder = Arc::new(move |provider_name: &str| {
        let mut f = Flags::parse(&[]).expect("empty flags parse");
        f.provider = provider_name.to_owned();
        let env_fn = |k: &str| std::env::var(k).ok();
        provider::build(&f, &cfg_owned, &env_fn, endpoint.clone())
    });

    let backend = Arc::new(AcpBackend::new(
        base_flags,
        Paths::from_root(paths.root()),
        cfg.clone(),
        built.lane,
        built.label,
        initial_model,
        acp_yolo,
        pending_resume,
        menu,
        host,
        cancel.clone(),
        lane_for,
    ));

    let log_file = open_acp_log(log_path);
    let serve_result = match log_file {
        Some(file) => {
            let traced_r = BufReader::new(TeeReader {
                inner: reader,
                log: Arc::clone(&file),
                tag: "<< ",
            });
            let traced_w = TeeWriter {
                inner: writer,
                log: file,
                tag: ">> ",
            };
            Server::new(traced_r, traced_w, Arc::clone(&backend))
                .serve(cancel.clone())
                .await
        }
        None => {
            Server::new(BufReader::new(reader), writer, Arc::clone(&backend))
                .serve(cancel.clone())
                .await
        }
    };

    backend.shutdown().await;
    serve_result.map(|()| 0)
}

/// Detached OS thread stdin bridge so `tokio::runtime::Runtime::drop` never
/// hangs waiting for an uncancellable Tokio blocking-pool `read(0)`.
fn spawn_stdin_reader() -> io::Result<ChannelReader> {
    let (tx, rx) = mpsc::channel::<io::Result<Vec<u8>>>(16);
    std::thread::Builder::new()
        .name("arbitrate-acp-stdin".into())
        .spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut buf = [0u8; 8192];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        let _ = tx.blocking_send(Err(err));
                        break;
                    }
                }
            }
        })?;
    Ok(ChannelReader {
        rx,
        buf: Vec::new(),
        pos: 0,
    })
}

struct ChannelReader {
    rx: mpsc::Receiver<io::Result<Vec<u8>>>,
    buf: Vec<u8>,
    pos: usize,
}

impl AsyncRead for ChannelReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.pos < self.buf.len() {
            let take = (self.buf.len() - self.pos).min(out.remaining());
            out.put_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            if self.pos == self.buf.len() {
                self.buf.clear();
                self.pos = 0;
            }
            return Poll::Ready(Ok(()));
        }
        match self.rx.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(Ok(())),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Err(err)),
            Poll::Ready(Some(Ok(bytes))) => {
                let take = bytes.len().min(out.remaining());
                out.put_slice(&bytes[..take]);
                if take < bytes.len() {
                    self.buf = bytes;
                    self.pos = take;
                }
                Poll::Ready(Ok(()))
            }
        }
    }
}

fn open_acp_log(raw: Option<&str>) -> Option<Arc<StdMutex<File>>> {
    let path = raw?.trim();
    if path.is_empty() {
        return None;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    let wd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let _ = writeln!(
        file,
        "\n=== arbitrate acp start cwd={wd} pid={} ===",
        std::process::id()
    );
    let _ = file.flush();
    Some(Arc::new(StdMutex::new(file)))
}

fn write_tagged_log(log: &Arc<StdMutex<File>>, tag: &str, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if let Ok(mut file) = log.lock() {
        let _ = file.write_all(tag.as_bytes());
        let _ = file.write_all(bytes);
        if bytes.last() != Some(&b'\n') {
            let _ = file.write_all(b"\n");
        }
        let _ = file.flush();
    }
}

struct TeeReader<R> {
    inner: R,
    log: Arc<StdMutex<File>>,
    tag: &'static str,
}

impl<R: AsyncRead + Unpin> AsyncRead for TeeReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &poll {
            let filled = buf.filled();
            if filled.len() > before {
                write_tagged_log(&self.log, self.tag, &filled[before..]);
            }
        }
        poll
    }
}

struct TeeWriter<W> {
    inner: W,
    log: Arc<StdMutex<File>>,
    tag: &'static str,
}

impl<W: AsyncWrite + Unpin> AsyncWrite for TeeWriter<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &poll
            && *n > 0
        {
            write_tagged_log(&self.log, self.tag, &buf[..*n]);
        }
        poll
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

type LaneBuilder = Arc<dyn Fn(&str) -> Result<BuiltProvider, String> + Send + Sync>;

struct ActiveSession {
    runtime: SessionRuntime,
    warnings: Arc<Warnings>,
    session_id: String,
    anchor_cwd: PathBuf,
}

impl ActiveSession {
    async fn shutdown(self) {
        for warning in self.runtime.shutdown().await {
            eprintln!("{warning}");
        }
        for warning in self.warnings.drain() {
            eprintln!("{warning}");
        }
    }
}

struct AcpState {
    active: Option<ActiveSession>,
    lane: Lane,
    label: String,
    model: String,
    pending_resume: Option<PendingResume>,
    menu: Option<Vec<ConfigOption>>,
}

/// Production ACP [`Backend`] backed by a per-`session/new` [`SessionRuntime`].
pub struct AcpBackend {
    base_flags: Flags,
    paths: Paths,
    cfg: Config,
    acp_yolo: bool,
    host: Host,
    session_cancel: CancelSignal,
    lane_for: LaneBuilder,
    state: AsyncMutex<AcpState>,
}

impl AcpBackend {
    #[allow(clippy::too_many_arguments)]
    fn new(
        base_flags: Flags,
        paths: Paths,
        cfg: Config,
        lane: Lane,
        label: String,
        model: String,
        acp_yolo: bool,
        pending_resume: Option<PendingResume>,
        menu: Option<Vec<ConfigOption>>,
        host: Host,
        session_cancel: CancelSignal,
        lane_for: LaneBuilder,
    ) -> Self {
        Self {
            base_flags,
            paths,
            cfg,
            acp_yolo,
            host,
            session_cancel,
            lane_for,
            state: AsyncMutex::new(AcpState {
                active: None,
                lane,
                label,
                model,
                pending_resume,
                menu,
            }),
        }
    }

    /// Shuts down any active [`SessionRuntime`] and drains warnings to stderr.
    pub async fn shutdown(&self) {
        let active = self.state.lock().await.active.take();
        if let Some(active) = active {
            active.shutdown().await;
        }
    }
}

impl Backend for AcpBackend {
    fn initialize(&self, params: InitializeParams) -> InitializeResult {
        InitializeResult {
            protocol_version: params.protocol_version,
            agent_capabilities: AgentCapabilities {
                load_session: false,
                prompt_capabilities: PromptCapabilities { image: true },
            },
        }
    }

    fn new_session<'a>(
        &'a self,
        params: NewSessionParams,
    ) -> BoxFuture<'a, Result<NewSessionResult, String>> {
        Box::pin(async move {
            let prev_cwd = std::env::current_dir().ok();
            // Validate & anchor process cwd BEFORE tearing down any existing
            // session or consuming `pending_resume`.
            let anchor = anchor_session(&params.cwd, None)?;

            let mut state = self.state.lock().await;
            let previous = state.active.take();
            let pending_resume = state.pending_resume.take();
            let lane = state.lane.clone();
            let label = state.label.clone();
            let model = state.model.clone();
            let menu = state.menu.clone();
            drop(state);

            if let Some(old) = previous {
                old.shutdown().await;
            }

            let built = start_acp_runtime(
                &self.base_flags,
                &self.paths,
                &self.cfg,
                &anchor.abs,
                lane,
                label,
                &model,
                self.acp_yolo,
                pending_resume,
                &self.host,
                &self.session_cancel,
            )
            .await;

            match built {
                Ok((runtime, warnings)) => {
                    let mut state = self.state.lock().await;
                    state.active = Some(ActiveSession {
                        runtime,
                        warnings,
                        session_id: anchor.name.clone(),
                        anchor_cwd: anchor.abs.clone(),
                    });
                    eprintln!(
                        "acp: session anchored cwd={} project={}",
                        anchor.abs.display(),
                        anchor.project_id
                    );
                    Ok(NewSessionResult {
                        session_id: anchor.name,
                        config_options: menu,
                    })
                }
                Err(err) => {
                    if let Some(prev) = prev_cwd {
                        let _ = std::env::set_current_dir(&prev);
                    }
                    Err(err)
                }
            }
        })
    }

    fn set_config_option<'a>(
        &'a self,
        params: SetConfigOptionParams,
    ) -> BoxFuture<'a, Result<SetConfigOptionResult, String>> {
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let Some(active) = state.active.as_ref() else {
                return Err(format!("unknown session {:?}", params.session_id));
            };
            if active.session_id.is_empty() || params.session_id != active.session_id {
                return Err(format!("unknown session {:?}", params.session_id));
            }
            if params.config_id != "model" {
                return Err(format!(
                    "unknown config id {:?} (only \"model\" is served)",
                    params.config_id
                ));
            }
            let Some(menu) = state.menu.as_ref() else {
                return Err(
                    "model selection unavailable on this session (no model menu was served)"
                        .to_owned(),
                );
            };
            if menu.len() != 1 || menu[0].id != "model" {
                return Err(
                    "model selection unavailable on this session (no model menu was served)"
                        .to_owned(),
                );
            }
            if !menu[0].options.iter().any(|o| o.value == params.value) {
                return Err(format!("unknown model value {:?}", params.value));
            }
            let Some((prov, model)) = params.value.split_once(':') else {
                return Err(format!(
                    "malformed model value {:?} (want \"provider:model\")",
                    params.value
                ));
            };
            let built = (self.lane_for)(prov).map_err(|err| format!("switch to {prov}: {err}"))?;
            let new_lane = built.lane.clone();

            let active = state.active.as_mut().expect("active verified above");
            active
                .runtime
                .set_lane_with_assets(new_lane.clone(), model, &self.paths)?;

            eprintln!("acp: model switched provider={prov} model={model}");
            state.lane = new_lane;
            state.label = built.label;
            state.model = model.to_owned();
            let menu = state.menu.as_mut().expect("menu verified above");
            menu[0].current_value = params.value;
            let updated = menu.clone();
            Ok(SetConfigOptionResult {
                config_options: updated,
            })
        })
    }

    fn prompt<'a>(
        &'a self,
        cancel: CancelSignal,
        params: PromptParams,
        updates: UpdateSink,
    ) -> BoxFuture<'a, Result<PromptResult, String>> {
        Box::pin(async move {
            let (model, router, assets_dir, anchor_cwd) = {
                let state = self.state.lock().await;
                let Some(active) = state.active.as_ref() else {
                    return Err("no active session; call session/new first".to_owned());
                };
                let assets_dir = active
                    .runtime
                    .is_saving()
                    .then(|| self.paths.project_assets(&active.anchor_cwd));
                (
                    active.runtime.agent.model().to_owned(),
                    active.runtime.router.clone(),
                    assets_dir,
                    active.anchor_cwd.clone(),
                )
            };

            let (text, images, files) =
                build_acp_prompt(&cancel, &model, &params, assets_dir.as_deref(), &router).await;

            if cancel.is_cancelled() {
                return Ok(PromptResult {
                    stop_reason: "cancelled".to_owned(),
                });
            }
            if text.is_empty() {
                return Ok(PromptResult {
                    stop_reason: "end_turn".to_owned(),
                });
            }

            let (mut rx, control) = {
                let state = self.state.lock().await;
                let Some(active) = state.active.as_ref() else {
                    return Err("no active session; call session/new first".to_owned());
                };
                let rx = active
                    .runtime
                    .agent
                    .prompt_files(&text, images, files, cancel.clone())?;
                let control = active.runtime.agent.control();
                (rx, control)
            };

            let mut first_err: Option<String> = None;
            while let Some(ev) = rx.recv().await {
                if let Event::ErrorEvent { err } = ev {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                    continue;
                }
                if let Some(update) = acp_update(&params.session_id, &anchor_cwd, &ev) {
                    updates.send(update).await;
                }
            }
            control.wait_idle().await;

            if cancel.is_cancelled() {
                return Ok(PromptResult {
                    stop_reason: "cancelled".to_owned(),
                });
            }
            if let Some(err) = first_err {
                return Err(err);
            }
            Ok(PromptResult {
                stop_reason: "end_turn".to_owned(),
            })
        })
    }
}

/// Curated ACP model dropdown rows per provider lane.
const CURATED_LANES: &[(&str, &[(&str, &str)])] = &[
    (
        "deepseek",
        &[(MODEL_V41_FLASH, "deepseek-flash (V4.1-Flash)")],
    ),
    (
        "anthropic",
        &[
            ("claude-sonnet-4-20250514", "claude-sonnet-4 (Anthropic)"),
            (
                "claude-3-5-sonnet-20241022",
                "claude-3.5-sonnet (Anthropic)",
            ),
        ],
    ),
    (
        "openai",
        &[
            ("gpt-4o", "gpt-4o (OpenAI)"),
            ("gpt-4o-mini", "gpt-4o-mini (OpenAI)"),
        ],
    ),
    (
        "gemini",
        &[
            ("gemini-2.0-flash", "gemini-2.0-flash (Gemini)"),
            ("gemini-1.5-pro", "gemini-1.5-pro (Gemini)"),
        ],
    ),
    ("glm", &[(MODEL_GLM_53, "glm-5.3 (GLM)")]),
];

/// Builds the ACP `session/new` `configOptions` model select dropdown.
///
/// Only providers with a resolved API key appear. When `open_code_rows` is
/// `Some(rows)` and non-empty, those refreshed OpenCode Go rows replace the
/// compiled [`OPENCODE_GO_MODELS`] baseline. Returns `None` if no provider is
/// keyed or if `current_model` is not in the resulting option set (freeform
/// startup model).
pub fn acp_model_menu(
    current_provider: Option<&str>,
    current_model: &str,
    cfg: &Config,
    env: EnvLookup<'_>,
    open_code_rows: Option<&[opencatalog::Row]>,
) -> Option<Vec<ConfigOption>> {
    let mut options = Vec::new();
    let mut current_value = String::new();

    for &(provider_name, models) in CURATED_LANES {
        if config::key_for_with(cfg, provider_name, env).is_empty() {
            continue;
        }
        for &(id, label) in models {
            let value = format!("{provider_name}:{id}");
            if current_value.is_empty()
                && current_provider.is_none_or(|p| p == provider_name)
                && id == current_model
            {
                current_value.clone_from(&value);
            }
            options.push(ConfigSelectOption {
                value,
                name: label.to_owned(),
            });
        }
    }

    if !config::key_for_with(cfg, "opencode", env).is_empty() {
        let rows: Vec<(&str, String)> = match open_code_rows.filter(|r| !r.is_empty()) {
            Some(live) => live
                .iter()
                .map(|r| (r.id.as_str(), format!("{} (OpenCode Go)", r.id)))
                .collect(),
            None => OPENCODE_GO_MODELS
                .iter()
                .map(|m| (m.id, format!("{} (OpenCode Go)", m.id)))
                .collect(),
        };
        for (id, label) in rows {
            let value = format!("opencode:{id}");
            if current_value.is_empty()
                && current_provider.is_none_or(|p| p == "opencode")
                && id == current_model
            {
                current_value.clone_from(&value);
            }
            options.push(ConfigSelectOption { value, name: label });
        }
    }

    if options.is_empty() || current_value.is_empty() {
        return None;
    }

    Some(vec![ConfigOption {
        id: "model".to_owned(),
        name: "Model".to_owned(),
        category: "model".to_owned(),
        kind: "select".to_owned(),
        current_value,
        options,
    }])
}

/// Maps an ACP image block MIME type to a file extension (`""` means unsupported
/// non-image MIME and is silently skipped by [`build_acp_prompt`]).
pub fn image_ext_for_mime(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => ".png",
        "image/jpeg" | "image/jpg" => ".jpg",
        "image/webp" => ".webp",
        "image/gif" => ".gif",
        "image/bmp" => ".bmp",
        "image/tiff" => ".tiff",
        "image/heic" => ".heic",
        _ => "",
    }
}

/// Builds the prompt text, image parts, and document file parts sent to the agent
/// from an ACP `session/prompt` request.
pub async fn build_acp_prompt(
    cancel: &CancelSignal,
    model: &str,
    params: &PromptParams,
    assets_dir: Option<&Path>,
    router: &Router,
) -> (String, Vec<ImagePart>, Vec<FilePart>) {
    let raw_text = params.prompt_text();
    let mut text = raw_text.clone();
    let mut images = Vec::new();

    for block in params.image_blocks() {
        let Ok(bytes) = STANDARD.decode(block.data.as_bytes()) else {
            continue;
        };
        let ext = image_ext_for_mime(&block.mime_type);
        if ext.is_empty() {
            continue;
        }
        let display = format!("pasted-image{ext}");
        let (marker, part) = vision::route_bytes(assets_dir, model, &display, &bytes, ext);
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&marker);
        if let Some(part) = part {
            images.push(part);
        }
    }

    let (text, files) = router.route_into(cancel, &raw_text, text).await;
    (text, images, files)
}

/// Maps one [`Event`] to an ACP `session/update` notification payload.
pub fn acp_update(session_id: &str, cwd: &Path, ev: &Event) -> Option<SessionUpdate> {
    match ev {
        Event::MessageDelta { delta, reasoning } => {
            let kind = if *reasoning {
                "agent_thought_chunk"
            } else {
                "agent_message_chunk"
            };
            Some(SessionUpdate {
                session_id: session_id.to_owned(),
                update: json!({
                    "sessionUpdate": kind,
                    "content": { "type": "text", "text": delta },
                }),
            })
        }
        Event::ToolDelta { delta, .. } => Some(SessionUpdate {
            session_id: session_id.to_owned(),
            update: json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": delta },
            }),
        }),
        Event::ToolExecStart {
            call_id,
            name,
            args,
        } => {
            let mut obj = Map::new();
            obj.insert("sessionUpdate".into(), json!("tool_call"));
            obj.insert("toolCallId".into(), json!(call_id));
            obj.insert("title".into(), json!(acp_tool_title(name, args)));
            obj.insert("name".into(), json!(name));
            obj.insert("kind".into(), json!(acp_tool_kind(name)));
            obj.insert("status".into(), json!("in_progress"));
            if let Some(locs) = acp_tool_locations(args, cwd) {
                obj.insert("locations".into(), Value::Array(locs));
            }
            if !args.is_empty() {
                obj.insert(
                    "rawInput".into(),
                    acp_raw_value(&acp_truncate(args, ACP_RAW_CAP)),
                );
            }
            Some(SessionUpdate {
                session_id: session_id.to_owned(),
                update: Value::Object(obj),
            })
        }
        Event::ToolExecEnd {
            call_id,
            name,
            args,
            result,
            err,
        } => {
            let status = if err.is_some() { "failed" } else { "completed" };
            let mut obj = Map::new();
            obj.insert("sessionUpdate".into(), json!("tool_call_update"));
            obj.insert("toolCallId".into(), json!(call_id));
            obj.insert("status".into(), json!(status));
            if let Some(content) = acp_tool_content(name, args, result, err.as_deref()) {
                obj.insert("content".into(), Value::Array(content));
            }
            let out = err.as_deref().unwrap_or(result.as_str());
            if !out.is_empty() {
                obj.insert(
                    "rawOutput".into(),
                    acp_raw_value(&acp_truncate(out, ACP_RAW_CAP)),
                );
            }
            Some(SessionUpdate {
                session_id: session_id.to_owned(),
                update: Value::Object(obj),
            })
        }
        _ => None,
    }
}

/// Truncates `s` to at most `max` bytes on a UTF-8 char boundary, appending
/// `"\n…[truncated]"` when truncated.
pub fn acp_truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut cut = max;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n…[truncated]", &s[..cut])
}

/// Parses JSON payloads into structured `Value` (objects/arrays/primitives) so
/// ACP detail panels pretty-print them; degrades plain text or truncated JSON
/// to `Value::String`.
pub fn acp_raw_value(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.to_owned()))
}

/// Builds a collapsed one-line tool title carrying the primary argument summary
/// (UTF-8 char-boundary truncated at 80 bytes with `"…"`).
pub fn acp_tool_title(name: &str, args: &str) -> String {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(args) else {
        return name.to_owned();
    };
    let get = |k: &str| map.get(k).and_then(Value::as_str).unwrap_or("");
    let what = match name {
        "read" | "list_dir" | "write" | "edit" | "fim_complete" => get("path"),
        "grep" => get("pattern"),
        "bash" | "monitor" => get("command"),
        "git" => get("subcommand"),
        "think" => get("task"),
        "webfetch" => get("url"),
        _ => "",
    };
    if what.is_empty() {
        return name.to_owned();
    }
    if what.len() > 80 {
        let mut cut = 80;
        while cut > 0 && !what.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{name} {}…", &what[..cut])
    } else {
        format!("{name} {what}")
    }
}

/// Maps tool names to ACP `ToolKind` values (`"other"` fallback for unknown tools).
pub fn acp_tool_kind(name: &str) -> &'static str {
    match name {
        "read" | "list_dir" | "references" => "read",
        "grep" => "search",
        "edit" | "write" | "fim_complete" => "edit",
        "bash" | "git" | "monitor" => "execute",
        "think" | "plan" | "propose" => "think",
        "webfetch" => "fetch",
        _ => "other",
    }
}

/// Derives ACP follow-along `locations` from tool JSON args (joining relative
/// paths against `cwd`, carrying positive `offset` as `line`).
pub fn acp_tool_locations(args: &str, cwd: &Path) -> Option<Vec<Value>> {
    #[derive(serde::Deserialize)]
    struct PathArgs {
        #[serde(default)]
        path: String,
        #[serde(default)]
        offset: i64,
    }
    let parsed: PathArgs = serde_json::from_str(args).ok()?;
    if parsed.path.is_empty() {
        return None;
    }
    let raw = Path::new(&parsed.path);
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        cwd.join(raw)
    };
    let mut loc = Map::new();
    loc.insert("path".into(), json!(abs.to_string_lossy()));
    if parsed.offset > 0 {
        loc.insert("line".into(), json!(parsed.offset));
    }
    Some(vec![Value::Object(loc)])
}

/// Builds `tool_call_update` `content` blocks — diff blocks for successful
/// `edit` calls ONLY. Never emits text content blocks (they fail strict client
/// zod validation and cause stuck spinners).
pub fn acp_tool_content(
    name: &str,
    args: &str,
    _result: &str,
    err: Option<&str>,
) -> Option<Vec<Value>> {
    if name != "edit" || err.is_some() {
        return None;
    }
    #[derive(serde::Deserialize)]
    struct EditArgs {
        #[serde(default)]
        path: String,
        #[serde(default)]
        old_string: String,
        #[serde(default)]
        new_string: String,
    }
    let parsed: EditArgs = serde_json::from_str(args).ok()?;
    if parsed.path.is_empty() {
        return None;
    }
    Some(vec![json!({
        "type": "diff",
        "path": parsed.path,
        "oldText": parsed.old_string,
        "newText": parsed.new_string,
    })])
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_llm::{ChatRequest, Event as LlmEvent, Provider, ProviderFuture, TurnDone};
    use arbitrate_tools::cancel::CancelSource;
    use tokio::sync::watch;

    struct StubProvider(&'static str);
    impl Provider for StubProvider {
        fn chat_stream<'a>(
            &'a self,
            _req: &'a ChatRequest,
            _cancel: watch::Receiver<bool>,
        ) -> ProviderFuture<'a> {
            Box::pin(async {
                let (tx, rx) = mpsc::channel(2);
                let _ = tx
                    .send(LlmEvent::TurnDone(TurnDone {
                        finish_reason: "stop".to_owned(),
                        input_tokens: 0,
                        output_tokens: 0,
                        cached_input_tokens: 0,
                    }))
                    .await;
                Ok(rx)
            })
        }
        fn name(&self) -> &str {
            self.0
        }
    }

    fn test_menu() -> Vec<ConfigOption> {
        vec![ConfigOption {
            id: "model".to_owned(),
            name: "Model".to_owned(),
            category: "model".to_owned(),
            kind: "select".to_owned(),
            current_value: "deepseek:deepseek-flash".to_owned(),
            options: vec![
                ConfigSelectOption {
                    value: "deepseek:deepseek-flash".to_owned(),
                    name: "deepseek-flash (V4.1-Flash)".to_owned(),
                },
                ConfigSelectOption {
                    value: "glm:glm-5.3".to_owned(),
                    name: "glm-5.3 (GLM)".to_owned(),
                },
            ],
        }]
    }

    fn make_backend(
        home: &Path,
        flags: Flags,
        menu: Option<Vec<ConfigOption>>,
        lane_for: LaneBuilder,
        cancel: CancelSignal,
    ) -> AcpBackend {
        let ds = Arc::new(arbitrate_deepseek::Client::new("test-key".into()).unwrap());
        AcpBackend::new(
            flags,
            Paths::from_root(home),
            Config::default(),
            Lane::DeepSeek(ds),
            String::new(),
            MODEL_V41_FLASH.to_owned(),
            false,
            None,
            menu,
            Host::default(),
            cancel,
            lane_for,
        )
    }

    fn default_lane_for() -> LaneBuilder {
        Arc::new(|prov: &str| match prov {
            "deepseek" => Ok(BuiltProvider {
                name: "deepseek",
                lane: Lane::DeepSeek(Arc::new(
                    arbitrate_deepseek::Client::new("k".into()).unwrap(),
                )),
                label: String::new(),
                model: MODEL_V41_FLASH,
                catalog_key: None,
            }),
            "glm" => Ok(BuiltProvider {
                name: "glm",
                lane: Lane::Provider(Arc::new(StubProvider("GLM"))),
                label: "GLM".to_owned(),
                model: MODEL_GLM_53,
                catalog_key: None,
            }),
            other => Err(format!("unknown provider {other}")),
        })
    }

    #[test]
    fn acp_backend_advertises_image_capability() {
        let tmp = tempfile::tempdir().unwrap();
        let (_src, sig) = CancelSource::new();
        let backend = make_backend(
            tmp.path(),
            Flags::parse(&[]).unwrap(),
            None,
            default_lane_for(),
            sig,
        );
        let res = backend.initialize(InitializeParams {
            protocol_version: 1,
        });
        assert_eq!(res.protocol_version, 1);
        assert!(!res.agent_capabilities.load_session);
        assert!(res.agent_capabilities.prompt_capabilities.image);
    }

    #[tokio::test]
    async fn acp_backend_serves_menu_switches_lane_and_rejects_invalid_config() {
        // Keep process cwd untouched (empty `cwd` anchors to the existing stable
        // test cwd) so lib unit tests never race with parallel tests spawning rustc;
        // cross-directory cwd reanchoring & failed second session/new live in
        // `tests/cli_acp.rs` in a dedicated integration-test process.
        let tmp = tempfile::tempdir().unwrap();
        let current = canonical_project_root(&std::env::current_dir().unwrap()).unwrap();
        let session_id = current
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| current.display().to_string());

        let (_src, sig) = CancelSource::new();
        let mut flags = Flags::parse(&[]).unwrap();
        flags.no_save = true;
        let backend = make_backend(
            &tmp.path().join("home"),
            flags.clone(),
            Some(test_menu()),
            default_lane_for(),
            sig.clone(),
        );

        // 1. No session yet -> rejected.
        assert!(
            backend
                .set_config_option(SetConfigOptionParams {
                    session_id: session_id.clone(),
                    config_id: "model".to_owned(),
                    value: "glm:glm-5.3".to_owned(),
                })
                .await
                .is_err()
        );

        // Empty cwd keeps current directory and serves model menu.
        let res = backend
            .new_session(NewSessionParams { cwd: String::new() })
            .await
            .unwrap();
        assert_eq!(res.session_id, session_id);
        assert_eq!(res.config_options.as_ref().unwrap()[0].id, "model");
        assert_eq!(
            res.config_options.as_ref().unwrap()[0].current_value,
            "deepseek:deepseek-flash"
        );
        {
            let st = backend.state.lock().await;
            let active = st.active.as_ref().unwrap();
            assert_eq!(active.runtime.policy().cwd(), current);
            assert_eq!(active.runtime.agent.model(), MODEL_V41_FLASH);
        }

        // Round-trip model switch: deepseek -> glm -> deepseek.
        let switched = backend
            .set_config_option(SetConfigOptionParams {
                session_id: session_id.clone(),
                config_id: "model".to_owned(),
                value: "glm:glm-5.3".to_owned(),
            })
            .await
            .unwrap();
        assert_eq!(switched.config_options[0].current_value, "glm:glm-5.3");
        assert_eq!(
            backend
                .state
                .lock()
                .await
                .active
                .as_ref()
                .unwrap()
                .runtime
                .agent
                .model(),
            "glm-5.3"
        );

        let back = backend
            .set_config_option(SetConfigOptionParams {
                session_id: session_id.clone(),
                config_id: "model".to_owned(),
                value: "deepseek:deepseek-flash".to_owned(),
            })
            .await
            .unwrap();
        assert_eq!(
            back.config_options[0].current_value,
            "deepseek:deepseek-flash"
        );
        assert_eq!(
            backend
                .state
                .lock()
                .await
                .active
                .as_ref()
                .unwrap()
                .runtime
                .agent
                .model(),
            MODEL_V41_FLASH
        );

        // 2. Unknown session.
        assert!(
            backend
                .set_config_option(SetConfigOptionParams {
                    session_id: "other".to_owned(),
                    config_id: "model".to_owned(),
                    value: "glm:glm-5.3".to_owned(),
                })
                .await
                .is_err()
        );

        // 3. Unknown config id.
        assert!(
            backend
                .set_config_option(SetConfigOptionParams {
                    session_id: session_id.clone(),
                    config_id: "thought".to_owned(),
                    value: "low".to_owned(),
                })
                .await
                .is_err()
        );

        // 4. Value not in menu.
        assert!(
            backend
                .set_config_option(SetConfigOptionParams {
                    session_id: session_id.clone(),
                    config_id: "model".to_owned(),
                    value: "glm:glm-4".to_owned(),
                })
                .await
                .is_err()
        );

        // 5. No menu served.
        let no_menu = make_backend(
            &tmp.path().join("home2"),
            flags.clone(),
            None,
            default_lane_for(),
            sig.clone(),
        );
        no_menu
            .new_session(NewSessionParams { cwd: String::new() })
            .await
            .unwrap();
        assert!(
            no_menu
                .set_config_option(SetConfigOptionParams {
                    session_id: session_id.clone(),
                    config_id: "model".to_owned(),
                    value: "glm:glm-5.3".to_owned(),
                })
                .await
                .is_err()
        );
        no_menu.shutdown().await;

        // 6. laneFor failure wraps provider name.
        let fail_lane = make_backend(
            &tmp.path().join("home3"),
            flags,
            Some(test_menu()),
            Arc::new(|_| Err("no key".to_owned())),
            sig,
        );
        fail_lane
            .new_session(NewSessionParams { cwd: String::new() })
            .await
            .unwrap();
        let err = fail_lane
            .set_config_option(SetConfigOptionParams {
                session_id,
                config_id: "model".to_owned(),
                value: "glm:glm-5.3".to_owned(),
            })
            .await
            .unwrap_err();
        assert!(err.contains("glm"), "{err}");
        fail_lane.shutdown().await;

        backend.shutdown().await;
    }
}
