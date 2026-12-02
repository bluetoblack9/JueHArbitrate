use tokio::sync::watch;

use crate::{ChatRequest, OpenAiProvider, Provider, ProviderFuture};

pub struct CompatibleProvider {
    name: String,
    inner: OpenAiProvider,
}

impl CompatibleProvider {
    pub fn new(name: String, inner: OpenAiProvider) -> Self {
        Self { name, inner }
    }
}

impl Provider for CompatibleProvider {
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        self.inner.chat_stream(request, cancel)
    }

    fn name(&self) -> &str {
        &self.name
    }
}
