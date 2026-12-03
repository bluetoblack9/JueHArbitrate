use std::time::Duration;

use reqwest::{Url, header};
use tokio::sync::watch;

use crate::sse::{self, Decoder};
use crate::transport::{DEFAULT_REQUEST_TIMEOUT, Transport, TransportClient};
use crate::{ChatRequest, Event, Provider, ProviderError, ProviderFuture, TurnDone};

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

#[derive(Default)]
struct StreamState {
    wire: wire::State,
    stopped: bool,
}

impl Decoder for StreamState {
    fn ingest(&mut self, payload: &str) -> Result<Vec<Event>, ProviderError> {
        if payload == "[DONE]" {
            self.stopped = true;
            return Ok(Vec::new());
        }
        self.wire
            .ingest(payload)
            .map(|text| text.into_iter().map(Event::TextDelta).collect())
            .map_err(ProviderError::Decode)
    }

    fn is_finished(&self) -> bool {
        self.stopped
    }

    fn finish(self) -> Option<(Vec<Event>, TurnDone)> {
        let (tools, done) = self.wire.finish();
        Some((tools.into_iter().map(Event::ToolCallDone).collect(), done))
    }
}

impl Provider for OpenAiProvider {
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        Box::pin(async move {
            if *cancel.borrow() || cancel.has_changed().is_err() {
                return Err(ProviderError::Cancelled);
            }
            let body = wire::encode(request).map_err(ProviderError::Encode)?;
            let mut builder = self
                .transport
                .openai_request(self.endpoint.clone(), &request.session_id)
                .header(header::CONTENT_TYPE, "application/json");
            if !self.api_key.is_empty() {
                builder = builder.bearer_auth(&self.api_key);
            }
            let builder = builder.body(body);
            sse::open(builder, cancel, StreamState::default()).await
        })
    }

    fn name(&self) -> &str {
        "OpenAI"
    }
}
