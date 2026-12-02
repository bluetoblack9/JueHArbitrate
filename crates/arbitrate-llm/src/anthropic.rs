use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::{Method, Url};
use tokio::sync::watch;

use crate::sse;
use crate::transport::{DEFAULT_REQUEST_TIMEOUT, Transport, TransportClient};
use crate::{ChatRequest, Provider, ProviderError, ProviderFuture};

mod stream;
mod wire;

pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";

pub struct AnthropicProvider {
    api_key: HeaderValue,
    transport: Transport,
}

impl AnthropicProvider {
    pub fn new(
        base_url: &str,
        api_key: &str,
        use_system_proxy: bool,
    ) -> Result<Self, ProviderError> {
        let invalid_base = || ProviderError::RequestConfig("invalid Anthropic base URL".into());
        let base = Url::parse(base_url).map_err(|_| invalid_base())?;
        if !matches!(base.scheme(), "http" | "https")
            || !base.has_host()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(invalid_base());
        }
        let mut api_key = HeaderValue::from_str(api_key)
            .map_err(|_| ProviderError::RequestConfig("invalid Anthropic API key header".into()))?;
        api_key.set_sensitive(true);
        let client = TransportClient::new(HeaderMap::new(), use_system_proxy)
            .map_err(ProviderError::transport)?;
        Ok(Self {
            api_key,
            transport: Transport::new(client, base, DEFAULT_REQUEST_TIMEOUT),
        })
    }
}

impl Provider for AnthropicProvider {
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        Box::pin(async move {
            if *cancel.borrow() || cancel.has_changed().is_err() {
                return Err(ProviderError::Cancelled);
            }
            if request.max_tokens <= 0 {
                return Err(ProviderError::RequestConfig(
                    "Anthropic max_tokens must be positive".into(),
                ));
            }
            let body = wire::encode(request).map_err(ProviderError::Encode)?;
            let builder = self
                .transport
                .request(Method::POST, "v1/messages")
                .map_err(ProviderError::RequestConfig)?
                .header("x-api-key", self.api_key.clone())
                .header("anthropic-version", "2023-06-01")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "text/event-stream")
                .body(body);
            sse::open(builder, cancel, stream::AnthropicDecoder::default()).await
        })
    }

    fn name(&self) -> &str {
        "Anthropic"
    }
}
