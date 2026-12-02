use arbitrate_llm::{ChatRequest, Event, Provider, ProviderError, ProviderFuture, TurnDone};
use tokio::sync::{mpsc, watch};

struct StubProvider;

impl Provider for StubProvider {
    fn chat_stream<'a>(
        &'a self,
        request: &'a ChatRequest,
        cancel: watch::Receiver<bool>,
    ) -> ProviderFuture<'a> {
        Box::pin(async move {
            if *cancel.borrow() {
                return Err(ProviderError::Cancelled);
            }

            let (sender, receiver) = mpsc::channel(2);
            sender
                .send(Event::TextDelta(request.model.clone()))
                .await
                .unwrap();
            sender
                .send(Event::TurnDone(TurnDone {
                    finish_reason: "stop".into(),
                    input_tokens: 7,
                    output_tokens: 2,
                    cached_input_tokens: 3,
                }))
                .await
                .unwrap();
            Ok(receiver)
        })
    }

    fn name(&self) -> &str {
        "stub"
    }
}

#[tokio::test]
async fn dyn_provider_exposes_stream_and_startup_error() {
    let provider: &dyn Provider = &StubProvider;
    let request = ChatRequest {
        model: "fixture-model".into(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_tokens: 0,
        session_id: String::new(),
    };
    let (cancel, signal) = watch::channel(false);

    assert_eq!(provider.name(), "stub");
    let mut events = provider
        .chat_stream(&request, signal.clone())
        .await
        .unwrap();
    assert!(matches!(
        events.recv().await,
        Some(Event::TextDelta(text)) if text == "fixture-model"
    ));
    assert!(matches!(
        events.recv().await,
        Some(Event::TurnDone(TurnDone {
            finish_reason,
            input_tokens: 7,
            output_tokens: 2,
            cached_input_tokens: 3,
        })) if finish_reason == "stop"
    ));
    assert!(events.recv().await.is_none());

    cancel.send(true).unwrap();
    assert!(matches!(
        provider.chat_stream(&request, signal).await,
        Err(ProviderError::Cancelled)
    ));
}
