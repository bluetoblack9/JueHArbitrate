use std::time::Duration;

use reqwest::{Url, header};
use tokio::sync::{mpsc, watch};

use crate::transport::{DEFAULT_REQUEST_TIMEOUT, Transport, TransportClient};
use crate::{ChatRequest, Provider, ProviderError, ProviderFuture};

mod stream;
mod wire;

const DEFAULT_ENDPOINT: &str = "https://api.openai.com/v1/chat/completions";

pub struct OpenAiProvider {
    api_key: String,
    endpoint: Url,
    transport: Transport,
}

impl OpenAiProvider {
    pub fn new(api_key: String) -> Result<Self, ProviderError> {
        let endpoint = Url::parse(DEFAULT_ENDPOINT)
            .map_err(|_| ProviderError::RequestConfig("invalid OpenAI default endpoint".into()))?;
        let client = TransportClient::new(header::HeaderMap::new(), true)
            .map_err(ProviderError::transport)?;
        Self::with_options(api_key, endpoint, client, DEFAULT_REQUEST_TIMEOUT)
    }

    pub fn with_options(
        api_key: String,
        endpoint: Url,
        client: TransportClient,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        if !matches!(endpoint.scheme(), "http" | "https")
            || !endpoint.has_host()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(ProviderError::RequestConfig(
                "invalid OpenAI endpoint".into(),
            ));
        }
        let transport = Transport::new(client, endpoint.clone(), timeout);
        Ok(Self {
            api_key,
            endpoint,
            transport,
        })
    }
}

impl Provider for OpenAiProvider {
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        mut cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        Box::pin(async move {
            if *cancel.borrow() || cancel.has_changed().is_err() {
                return Err(ProviderError::Cancelled);
            }
            let body = wire::encode(request).map_err(ProviderError::Encode)?;
            let send = self
                .transport
                .openai_request(self.endpoint.clone(), &request.session_id)
                .header(header::CONTENT_TYPE, "application/json")
                .bearer_auth(&self.api_key)
                .body(body)
                .send();
            let response = tokio::select! {
                biased;
                _ = cancel.wait_for(|value| *value) => return Err(ProviderError::Cancelled),
                response = send => response.map_err(ProviderError::transport)?,
            };
            if !response.status().is_success() {
                return Err(ProviderError::HttpStatus {
                    status: response.status().as_u16(),
                });
            }
            let (tx, rx) = mpsc::channel(16);
            // Keep room for a terminal event even when the consumer stops draining.
            let terminal =
                tx.clone().reserve_owned().await.map_err(|_| {
                    ProviderError::InvalidStream("event receiver closed during setup")
                })?;
            tokio::spawn(stream::pump(response, cancel, tx, terminal));
            Ok(rx)
        })
    }

    fn name(&self) -> &str {
        "OpenAI"
    }
}
