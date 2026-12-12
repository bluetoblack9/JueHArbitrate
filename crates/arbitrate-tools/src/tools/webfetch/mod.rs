//! A bounded text reader with per-hop URL and DNS validation.

mod render;
mod validate;

use std::future::Future;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::time::Duration;

use flate2::write::MultiGzDecoder;
use reqwest::StatusCode;
use reqwest::header::{self, HeaderMap};
use serde::Deserialize;

use crate::cancel::ExecContext;
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, floor_char_boundary, missing_field,
    truncate_args, unmarshal_strict,
};

use self::render::{body_as_text, simplify, supported_type};
use self::validate::{Destination, parse_url, redirect_url, validate, validate_addresses};

const NAME: &str = "webfetch";
const FIELDS: &[&str] = &["url", "max_bytes"];
const SCHEMA: &str = r#"{
    "type":"object","additionalProperties":false,"required":["url"],
    "properties":{
        "url":{"type":"string","description":"An absolute HTTPS URL for a public destination."},
        "max_bytes":{"type":"integer","default":65536,"description":"Maximum decoded body size. Use 1024–262144 bytes or 0 for the default."}
    }
}"#;
const HARD_BODY_LIMIT: usize = 256 * 1024;
const ENCODED_LIMIT: usize = 2 * 1024 * 1024;
const ERROR_LIMIT: usize = 200;
const MAX_REDIRECTS: usize = 5;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Default, Clone)]
pub struct WebFetchOptions {
    pub allow_http: bool,
    /// None uses ports 80, 443, 8080, and 8443.
    pub allowed_ports: Option<Vec<u16>>,
}

pub struct WebFetch {
    options: WebFetchOptions,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Args {
    url: String,
    max_bytes: usize,
}

impl WebFetch {
    pub fn new(options: WebFetchOptions) -> Self {
        Self { options }
    }

    async fn execute_request(
        &self,
        ctx: &ExecContext,
        transport: &impl Transport,
        url: &str,
        limit: usize,
        timeout: Duration,
    ) -> Result<String, ToolError> {
        let fetch = tokio::time::timeout(timeout, self.fetch(transport, url, limit));
        let result = if let Some(cancel) = ctx.cancel() {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(ToolError::Cancelled(NAME.into())),
                result = fetch => result,
            }
        } else {
            fetch.await
        };
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled(NAME.into()));
        }
        let output = match result {
            Ok(Ok(response)) => response,
            Ok(Err(failure)) => failure.render(),
            Err(_) => Failure::new("timeout", "request deadline exceeded").render(),
        };
        Ok(output)
    }

    async fn fetch(
        &self,
        transport: &impl Transport,
        url: &str,
        limit: usize,
    ) -> Result<String, Failure> {
        let mut next = parse_url(url)?;
        let original = next.clone();
        let mut redirects = 0;
        loop {
            let target = validate(next, &self.options)?;
            let addresses = if let Some(ip) = target.literal {
                vec![SocketAddr::new(ip, target.port)]
            } else {
                transport.resolve(&target.host, target.port).await?
            };
            validate_addresses(&addresses, target.port)?;
            let response = transport.get(&target, &addresses).await?;
            if !is_redirect(response.status) {
                return render_response(response, &original, &target.url, limit).await;
            }
            if redirects == MAX_REDIRECTS {
                return Err(Failure::new("blocked target", "redirect limit exceeded"));
            }
            let location = response
                .headers
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| Failure::new("http error", "redirect has no valid Location"))?;
            next = redirect_url(&target.url, location)?;
            redirects += 1;
        }
    }
}

impl Tool for WebFetch {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        "Read public documentation using HTTPS GET. Validates each redirect and returns size-capped text, including simplified HTML, JSON, XML and Markdown."
    }

    fn schema_json(&self) -> &str {
        SCHEMA
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn plan_analyze_check(&self, _: &str) -> PlanAnalyzeDecision {
        PlanAnalyzeDecision::Allow
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: Args = unmarshal_strict(NAME, raw, FIELDS)?;
            if args.url.trim().is_empty() {
                return Err(missing_field(NAME, "url", raw, FIELDS));
            }
            let limit = match args.max_bytes {
                0 => 64 * 1024,
                bytes @ 1024..=HARD_BODY_LIMIT => bytes,
                _ => {
                    return Err(ToolError::InvalidArgs(
                        "webfetch: max_bytes must be between 1024 and 262144".into(),
                    ));
                }
            };
            self.execute_request(ctx, &HttpTransport, &args.url, limit, REQUEST_TIMEOUT)
                .await
        })
    }
}

#[derive(Debug)]
struct Failure {
    category: &'static str,
    detail: String,
}

impl Failure {
    fn new(category: &'static str, detail: impl Into<String>) -> Self {
        Self {
            category,
            detail: detail.into(),
        }
    }

    fn render(&self) -> String {
        format!("[{NAME}: {}] {}", self.category, self.detail)
    }
}

trait Transport: Sync {
    type Body: ChunkRead + Send;

    fn resolve(
        &self,
        host: &str,
        port: u16,
    ) -> impl Future<Output = Result<Vec<SocketAddr>, Failure>> + Send;
    fn get(
        &self,
        target: &Destination,
        addresses: &[SocketAddr],
    ) -> impl Future<Output = Result<Response<Self::Body>, Failure>> + Send;
}

trait ChunkRead {
    fn chunk(
        &mut self,
    ) -> impl Future<Output = Result<Option<impl AsRef<[u8]> + Send>, Failure>> + Send;
}

struct Response<B> {
    status: StatusCode,
    headers: HeaderMap,
    body: B,
}

struct HttpTransport;

impl Transport for HttpTransport {
    type Body = reqwest::Response;

    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, Failure> {
        tokio::net::lookup_host((host, port))
            .await
            .map(|addresses| addresses.collect())
            .map_err(|error| {
                Failure::new("fetch error", truncate_args(&format!("DNS: {error}"), 512))
            })
    }

    async fn get(
        &self,
        target: &Destination,
        addresses: &[SocketAddr],
    ) -> Result<Response<Self::Body>, Failure> {
        // Use a fresh client per hop. Host and TLS server name come from the
        // unchanged URL, while all dial candidates come from this hop's check.
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_gzip()
            .no_brotli()
            .no_zstd()
            .no_deflate()
            .pool_max_idle_per_host(0);
        if target.literal.is_none() {
            builder = builder.resolve_to_addrs(&target.host, addresses);
        }
        let response = builder.build().map_err(request_error)?
            .get(target.url.clone())
            .header(header::USER_AGENT, "arbitrate-webfetch/0.1")
            .header(header::ACCEPT, "text/html,application/xhtml+xml,application/xml;q=0.9,application/json,text/plain,text/markdown,*/*;q=0.5")
            .header(header::ACCEPT_ENCODING, "gzip")
            .send().await.map_err(request_error)?;
        Ok(Response {
            status: response.status(),
            headers: response.headers().clone(),
            body: response,
        })
    }
}

impl ChunkRead for reqwest::Response {
    async fn chunk(&mut self) -> Result<Option<impl AsRef<[u8]> + Send>, Failure> {
        self.chunk().await.map_err(request_error)
    }
}

fn request_error(error: reqwest::Error) -> Failure {
    let category = if error.is_timeout() {
        "timeout"
    } else {
        "fetch error"
    };
    Failure::new(
        category,
        truncate_args(&error.without_url().to_string(), 512),
    )
}

fn is_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

async fn render_response(
    mut response: Response<impl ChunkRead + Send>,
    original: &reqwest::Url,
    final_url: &reqwest::Url,
    limit: usize,
) -> Result<String, Failure> {
    let content_type = response
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let encoding = response.headers.get(header::CONTENT_ENCODING);
    if !response.status.is_success() {
        let snippet = read_body(&mut response.body, encoding, ERROR_LIMIT)
            .await
            .ok();
        let snippet = snippet
            .as_ref()
            .map(|body| body_as_text(&body.bytes, body.truncated))
            .unwrap_or_default();
        return Err(Failure::new(
            "http error",
            format!(
                "Status: {}\nContent-Type: {}\nBody snippet: {}",
                response.status,
                truncate_args(content_type, ERROR_LIMIT),
                truncate_args(snippet.trim(), ERROR_LIMIT),
            ),
        ));
    }
    let media = supported_type(content_type).ok_or_else(|| {
        Failure::new(
            "blocked target",
            format!(
                "unsupported response Content-Type {:?}",
                truncate_args(content_type, ERROR_LIMIT)
            ),
        )
    })?;
    let body = read_body(&mut response.body, encoding, limit).await?;
    let mut text = simplify(&media, &body_as_text(&body.bytes, body.truncated));
    let truncated = body.truncated || text.len() > limit;
    text.truncate(floor_char_boundary(&text, limit));
    let truncation = if truncated {
        format!(
            " (truncated at {limit}; re-fetch with max_bytes={} for more)",
            (limit * 2).min(HARD_BODY_LIMIT)
        )
    } else {
        String::new()
    };

    let origin = if original != final_url {
        format!(
            "URL: {}\nFinal URL: {}",
            truncate_args(original.as_str(), 2048),
            truncate_args(final_url.as_str(), 2048)
        )
    } else {
        format!("URL: {}", truncate_args(final_url.as_str(), 2048))
    };
    Ok(format!(
        "{origin}\nStatus: {}\nContent-Type: {}\nSize: {} bytes{truncation}\n\n{text}",
        response.status,
        truncate_args(content_type, ERROR_LIMIT),
        text.len(),
    ))
}

struct Bounded {
    bytes: Vec<u8>,
    limit: usize,
    truncated: bool,
}

impl Bounded {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            truncated: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) -> usize {
        let count = (self.limit - self.bytes.len()).min(bytes.len());
        self.bytes.extend_from_slice(&bytes[..count]);
        self.truncated |= count < bytes.len();
        count
    }
}

impl Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.push(bytes);
        if self.truncated {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "decoded body limit reached",
            ));
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

async fn read_body(
    source: &mut (impl ChunkRead + Send),
    encoding: Option<&header::HeaderValue>,
    limit: usize,
) -> Result<Bounded, Failure> {
    let method = encoding.map(|value| {
        value
            .to_str()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    });
    let mut output = Bounded::new(limit);
    match method.as_deref() {
        None | Some("identity") => {
            while let Some(chunk) = source.chunk().await? {
                output.push(chunk.as_ref());
                if output.truncated {
                    break;
                }
            }
        }
        Some("gzip") => {
            let mut decoder = MultiGzDecoder::new(&mut output);
            let mut remaining = ENCODED_LIMIT;
            while let Some(chunk) = source.chunk().await? {
                let bytes = chunk.as_ref();
                let count = remaining.min(bytes.len());
                if let Err(error) = decoder.write_all(&bytes[..count]) {
                    if decoder.get_ref().truncated {
                        drop(decoder);
                        return Ok(output);
                    }
                    return Err(Failure::new("fetch error", format!("gzip: {error}")));
                }
                if count != bytes.len() {
                    return Err(Failure::new("fetch error", "encoded body limit exceeded"));
                }
                remaining -= count;
            }
            if let Err(error) = decoder.try_finish()
                && !decoder.get_ref().truncated
            {
                return Err(Failure::new("fetch error", format!("gzip: {error}")));
            }
        }
        _ => return Err(Failure::new("fetch error", "unsupported Content-Encoding")),
    }
    Ok(output)
}

#[cfg(test)]
mod tests;
