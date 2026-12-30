//! User-configured webhook delivery and offline configuration validation.

use std::{collections::HashMap, sync::Arc, time::Duration};

use arbitrate_core::config::PushWebhook;
use reqwest::{Client, RequestBuilder, StatusCode, Url, redirect::Policy};
use serde_json::json;
use tokio::task::JoinSet;

use crate::cancel::CancelSignal;

use super::{feishu_bot, notify::WebhookDispatcher};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum Format {
    Raw,
    Ntfy,
    Slack,
    Discord,
    Template,
    Feishu,
}

impl Format {
    fn from_target(target: &PushWebhook) -> Result<Self, String> {
        match target.format.as_str() {
            "" | "raw" => Ok(Self::Raw),
            "ntfy" => Ok(Self::Ntfy),
            "slack" => Ok(Self::Slack),
            "discord" => Ok(Self::Discord),
            "template" => Ok(Self::Template),
            "feishu" => Ok(Self::Feishu),
            _ => Err("unknown format (valid: ntfy, slack, discord, feishu, template, raw)".into()),
        }
    }
}

enum Delivery {
    Http { url: Url, format: Format },
    Feishu(Arc<feishu_bot::TokenCache>),
}

struct Target {
    index: usize,
    config: PushWebhook,
    delivery: Delivery,
}

/// A reusable dispatcher over valid push targets, sharing clients and Feishu tokens.
#[derive(Clone)]
pub struct PushService {
    client: Client,
    feishu_client: Client,
    targets: Arc<[Target]>,
}

impl PushService {
    /// Drops invalid targets with a diagnostic. An empty or all-invalid configuration returns `None`.
    pub fn new(configs: &[PushWebhook]) -> Option<Self> {
        let mut tokens = HashMap::new();
        let targets: Vec<_> = configs
            .iter()
            .enumerate()
            .filter_map(|(index, config)| match prepare(config, &mut tokens) {
                Ok(delivery) => Some(Target {
                    index,
                    config: config.clone(),
                    delivery,
                }),
                Err(err) => {
                    eprintln!("routines: push target [{index}] dropped: {err}");
                    None
                }
            })
            .collect();
        if targets.is_empty() {
            return None;
        }
        // Feishu sends credentials to fixed official endpoints. Only ordinary webhooks follow redirects.
        let clients = new_client(Policy::default())
            .and_then(|client| Ok((client, new_client(Policy::none())?)));
        let (client, feishu_client) = match clients {
            Ok(clients) => clients,
            Err(err) => {
                eprintln!("routines: push disabled: {err}");
                return None;
            }
        };
        Some(Self {
            client,
            feishu_client,
            targets: targets.into(),
        })
    }

    /// Captures the host's cancellation signal. Calling the dispatcher waits for all matching sends.
    pub fn dispatcher(&self, cancel: CancelSignal) -> WebhookDispatcher {
        let service = self.clone();
        Arc::new(move |event, title, body| {
            let service = service.clone();
            let cancel = cancel.clone();
            Box::pin(async move {
                service.send(&event, &title, &body, &cancel).await;
            })
        })
    }

    async fn send(&self, event: &str, title: &str, body: &str, cancel: &CancelSignal) {
        if cancel.is_cancelled() {
            return;
        }
        let mut tasks = JoinSet::new();
        for (position, target) in self.targets.iter().enumerate() {
            if !target.config.events.is_empty()
                && !target.config.events.iter().any(|item| item == event)
            {
                continue;
            }
            let service = self.clone();
            let (event, title, body) = (event.to_owned(), title.to_owned(), body.to_owned());
            let cancel = cancel.clone();
            tasks.spawn(async move {
                let target = &service.targets[position];
                let result = match &target.delivery {
                    Delivery::Http { url, format } => {
                        send_http(
                            &service.client,
                            url,
                            *format,
                            &target.config.template,
                            &event,
                            &title,
                            &body,
                            &cancel,
                            true,
                        )
                        .await
                    }
                    Delivery::Feishu(cache) => {
                        let text = feishu_bot::notification_text(&title, &body);
                        cache
                            .send(&service.feishu_client, &target.config, &text, &cancel)
                            .await
                    }
                };
                if let Err(err) = result
                    && !matches!(err, SendError::Cancelled)
                {
                    eprintln!("routines: push target [{}]: {err}", target.index);
                }
            });
        }
        while let Some(result) = tasks.join_next().await {
            if result.is_err() {
                eprintln!("routines: push target task failed");
            }
        }
    }
}

/// Checks the format and URL offline. Delivery also checks format-specific fields.
pub fn validate(config: &PushWebhook) -> Result<(), String> {
    destination(config).map(|_| ())
}

/// Sends one test notification, bypassing the configured event filter.
pub async fn probe(config: &PushWebhook, cancel: &CancelSignal) -> Result<(), String> {
    const TITLE: &str = "arbitrate webhook test";
    const BODY: &str = "If you can read this, your arbitrate push webhook is configured correctly.";
    let delivery = prepare(config, &mut HashMap::new())?;
    match delivery {
        Delivery::Http { url, format } => {
            let client = new_client(Policy::default())?;
            send_http(
                &client,
                &url,
                format,
                &config.template,
                "test",
                TITLE,
                BODY,
                cancel,
                false,
            )
            .await
        }
        Delivery::Feishu(cache) => {
            let client = new_client(Policy::none())?;
            cache
                .send(
                    &client,
                    config,
                    "If you can read this, your arbitrate feishu bot push is configured correctly.",
                    cancel,
                )
                .await
        }
    }
    .map_err(|err| err.to_string())
}

fn destination(config: &PushWebhook) -> Result<(Format, Option<Url>), String> {
    let format = Format::from_target(config)?;
    if matches!(format, Format::Feishu) {
        return Ok((format, None));
    }
    let Some((scheme, authority)) = config.url.split_once("://") else {
        return Err("webhook URL must use http or https and include a host".into());
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || authority.starts_with(['/', '\\'])
    {
        return Err("webhook URL must use http or https and include a host".into());
    }
    let url = Url::parse(&config.url).map_err(|_| "invalid webhook URL")?;
    if !url.has_host() {
        return Err("webhook URL must include a host".into());
    }
    Ok((format, Some(url)))
}

fn prepare(
    config: &PushWebhook,
    tokens: &mut HashMap<String, Arc<feishu_bot::TokenCache>>,
) -> Result<Delivery, String> {
    let (format, url) = destination(config)?;
    if matches!(format, Format::Template) && config.template.trim().is_empty() {
        return Err("template format requires a non-empty template".into());
    }
    Ok(match url {
        Some(url) => Delivery::Http { url, format },
        None => {
            feishu_bot::validate(config)?;
            let cache = tokens.entry(config.app_id.clone()).or_insert_with(|| {
                Arc::new(feishu_bot::TokenCache::new(
                    &config.app_id,
                    &config.app_secret,
                ))
            });
            Delivery::Feishu(cache.clone())
        }
    })
}

fn new_client(redirects: Policy) -> Result<Client, String> {
    // Apply exclusions at proxy selection time, including each redirect hop.
    // A local receiver's URL and notification must stay on this machine even
    // when the scheduler inherited a proxy but no NO_PROXY setting.
    let mut builder = Client::builder().no_proxy();
    if std::env::var_os("REQUEST_METHOD").is_none() {
        let setting = |name: &str| {
            std::env::var(name)
                .or_else(|_| std::env::var(name.to_ascii_lowercase()))
                .ok()
        };
        let bypass = format!(
            "localhost,localhost.,127.0.0.0/8,::1,::ffff:127.0.0.0/104,{}",
            setting("NO_PROXY").unwrap_or_default()
        );
        let proxies = [
            setting("HTTP_PROXY").and_then(|url| reqwest::Proxy::http(url).ok()),
            setting("HTTPS_PROXY").and_then(|url| reqwest::Proxy::https(url).ok()),
            setting("ALL_PROXY").and_then(|url| reqwest::Proxy::all(url).ok()),
        ];
        for proxy in proxies.into_iter().flatten() {
            builder = builder.proxy(proxy.no_proxy(reqwest::NoProxy::from_string(&bypass)));
        }
    }
    builder
        .timeout(REQUEST_TIMEOUT)
        .redirect(redirects)
        .referer(false)
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| "could not initialize the push HTTP client".into())
}

#[derive(Debug)]
pub(super) enum SendError {
    Build(&'static str),
    Transport,
    Http(StatusCode),
    Response(&'static str),
    Business(&'static str, i64),
    Cancelled,
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Build(msg) | Self::Response(msg) => f.write_str(msg),
            Self::Transport => f.write_str("push HTTP transport failed or timed out"),
            Self::Http(status) => write!(f, "push HTTP {}", status.as_u16()),
            Self::Business(stage, code) => write!(f, "Feishu {stage} returned code {code}"),
            Self::Cancelled => f.write_str("push cancelled"),
        }
    }
}

/// Sends and reads a response within the client's per-request timeout.
/// Feishu responses are retained up to a fixed limit; ordinary responses are drained.
pub(super) async fn exchange(
    request: RequestBuilder,
    cancel: &CancelSignal,
    collect_body: bool,
) -> Result<(StatusCode, Vec<u8>), SendError> {
    let (client, request) = request.build_split();
    let request = request.map_err(|_| SendError::Build("could not build push request"))?;
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(SendError::Cancelled),
        result = async {
            let mut response = client.execute(request).await.map_err(|_| SendError::Transport)?;
            let status = response.status();
            let mut bytes = Vec::new();
            // Error replies are classified by status even if their bodies are incomplete.
            if status.as_u16() < 400 {
                while let Some(chunk) = response.chunk().await.map_err(|_| SendError::Transport)? {
                    if collect_body {
                        const MAX_RESPONSE_BYTES: usize = 64 * 1024;
                        if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                            return Err(SendError::Response("Feishu response exceeded the body limit"));
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                }
            }
            Ok((status, bytes))
        } => result,
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_http(
    client: &Client,
    url: &Url,
    format: Format,
    template: &str,
    event: &str,
    title: &str,
    body: &str,
    cancel: &CancelSignal,
    retry: bool,
) -> Result<(), SendError> {
    for attempt in 0..2 {
        let request = client.post(url.clone());
        let request = match format {
            Format::Raw => request.json(&json!({"event": event, "title": title, "body": body})),
            Format::Ntfy => request
                .header("Title", title)
                .header("Tags", event)
                .body(body.to_owned()),
            Format::Slack => request.json(&json!({"text": format!("{title}\n{body}")})),
            Format::Discord => request.json(&json!({"content": format!("**{title}**\n{body}")})),
            Format::Template => request
                .header("content-type", "application/json")
                .body(render_template(template, event, title, body)?),
            Format::Feishu => unreachable!("Feishu dispatches via its IM API"),
        };
        let result = match exchange(request, cancel, false).await {
            Ok((status, _)) if status.as_u16() >= 400 => Err(SendError::Http(status)),
            Ok(_) => Ok(()),
            Err(err) => Err(err),
        };
        let transient = match &result {
            Err(SendError::Transport) => true,
            Err(SendError::Http(status)) => status.is_server_error(),
            _ => false,
        };
        if attempt != 0 || !retry || !transient || cancel.is_cancelled() {
            return result;
        }
    }
    unreachable!("delivery returns after at most two attempts")
}

fn render_template(
    template: &str,
    event: &str,
    title: &str,
    body: &str,
) -> Result<String, SendError> {
    let mut rendered = template.to_owned();
    for (placeholder, value) in [
        ("{{title}}", title),
        ("{{body}}", body),
        ("{{event}}", event),
    ] {
        let escaped = serde_json::to_string(value).expect("serializing a string is infallible");
        rendered = rendered.replace(placeholder, &escaped[1..escaped.len() - 1]);
    }
    serde_json::from_str::<&serde_json::value::RawValue>(&rendered)
        .map_err(|_| SendError::Build("template did not render valid JSON"))?;
    Ok(rendered)
}
