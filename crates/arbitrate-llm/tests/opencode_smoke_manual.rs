use arbitrate_core::pricing::{MODEL_OPENCODE_V41_FLASH, OPENCODE_GO_MODELS};
use arbitrate_llm::opencatalog::{self, CatalogError, Model, Snapshot};
use arbitrate_llm::transport::{DEFAULT_REQUEST_TIMEOUT, TransportClient};
use arbitrate_llm::{
    ChatRequest, CompatibleProvider, Event, Message, OpenAiProvider, Provider, ProviderError,
    TurnDone,
};
use reqwest::{Url, header::HeaderMap};
use tokio::sync::watch;

const OPENCODE_CHAT_ENDPOINT: &str = "https://opencode.ai/inference/go/openai/v1/chat/completions";

fn opencode_smoke_gate(flag: Option<&str>, key: Option<&str>) -> Option<String> {
    if flag != Some("1") {
        return None;
    }
    key.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn require_release_ua(is_debug: bool) -> Result<&'static str, &'static str> {
    if is_debug {
        Err("OpenCode UA eligibility smoke must run with --release to send arbitrate/<version>")
    } else {
        Ok(concat!("arbitrate/", env!("CARGO_PKG_VERSION")))
    }
}

fn select_paid_chat_model(snapshot: &Snapshot, explicit: Option<&str>) -> Option<String> {
    if let Some(requested) = explicit.map(str::trim).filter(|value| !value.is_empty()) {
        return snapshot
            .models
            .iter()
            .find(|model| model.id == requested && !model.free)
            .map(|model| model.id.clone());
    }
    if snapshot
        .models
        .iter()
        .any(|model| model.id == MODEL_OPENCODE_V41_FLASH && !model.free)
    {
        return Some(MODEL_OPENCODE_V41_FLASH.to_owned());
    }
    snapshot
        .models
        .iter()
        .find(|model| !model.free)
        .map(|model| model.id.clone())
}

fn format_catalog_report(ua: &str, model_in_builtin_table: bool, catalog_models: usize) -> String {
    format!(
        "opencode_catalog_smoke: status=ok ua={ua} model_in_builtin_table={model_in_builtin_table} model_free=false catalog_models={catalog_models}",
    )
}

fn format_chat_report(ua: &str, text_bytes: usize, done: &TurnDone) -> String {
    format!(
        "opencode_chat_smoke: status=ok ua={ua} endpoint={OPENCODE_CHAT_ENDPOINT} text_bytes={text_bytes} input_tokens={} output_tokens={} cached_input_tokens={}",
        done.input_tokens, done.output_tokens, done.cached_input_tokens,
    )
}

fn summarize_catalog_error(error: &CatalogError) -> String {
    match error {
        CatalogError::MissingKey => "missing_key".into(),
        CatalogError::RequestConfig => "request_config".into(),
        CatalogError::Transport(err) if err.is_timeout() => "transport timeout".into(),
        CatalogError::Transport(_) => "transport".into(),
        CatalogError::HttpStatus { status, .. } => format!("http status {status}"),
        CatalogError::BodyTooLarge => "body_too_large".into(),
        CatalogError::Decode { category, .. } => format!("decode {category:?}"),
        CatalogError::NoUsableModels => "no_usable_models".into(),
        CatalogError::BackgroundTask(_) => "background_task".into(),
    }
}

fn summarize_provider_error(error: &ProviderError) -> String {
    match error {
        ProviderError::RequestConfig(_) => "request_config".into(),
        ProviderError::Encode(_) => "encode".into(),
        ProviderError::Transport(err) if err.is_timeout() => "transport timeout".into(),
        ProviderError::Transport(_) => "transport".into(),
        ProviderError::HttpStatus { status } => format!("http status {status}"),
        ProviderError::Decode(_) => "decode".into(),
        ProviderError::InvalidStream(reason) => format!("invalid_stream {reason}"),
        ProviderError::Cancelled => "cancelled".into(),
    }
}

#[test]
fn opencode_smoke_enforces_release_ua_paid_catalog_model_and_controlled_logs() {
    assert_eq!(opencode_smoke_gate(None, None), None);
    assert_eq!(opencode_smoke_gate(Some("1"), None), None);
    assert_eq!(opencode_smoke_gate(Some("1"), Some(" ")), None);
    assert_eq!(opencode_smoke_gate(Some(" 1 "), Some("fixture-key")), None);
    assert_eq!(opencode_smoke_gate(Some("yes"), Some("fixture-key")), None);
    assert_eq!(
        opencode_smoke_gate(Some("1"), Some(" fixture-key ")).as_deref(),
        Some("fixture-key")
    );

    assert!(require_release_ua(true).is_err());
    assert_eq!(
        require_release_ua(false),
        Ok(concat!("arbitrate/", env!("CARGO_PKG_VERSION")))
    );

    let model = |id: &str, free: bool| Model {
        id: id.into(),
        label: id.into(),
        context: 128_000,
        input_per_mtok: if free { 0.0 } else { 1.0 },
        hit_per_mtok: 0.0,
        output_per_mtok: if free { 0.0 } else { 2.0 },
        free,
    };
    let snapshot = Snapshot {
        fetched_at: Some(100),
        models: vec![
            model("demo-free", true),
            model("paid-model", false),
            model(MODEL_OPENCODE_V41_FLASH, false),
        ],
    };
    assert_eq!(
        select_paid_chat_model(&snapshot, None).as_deref(),
        Some(MODEL_OPENCODE_V41_FLASH)
    );
    assert_eq!(
        select_paid_chat_model(&snapshot, Some(" paid-model ")).as_deref(),
        Some("paid-model")
    );
    assert_eq!(select_paid_chat_model(&snapshot, Some("demo-free")), None);
    assert_eq!(select_paid_chat_model(&snapshot, Some("not-in-cat")), None);

    let only_free = Snapshot {
        fetched_at: Some(100),
        models: vec![model("demo-free", true)],
    };
    assert_eq!(select_paid_chat_model(&only_free, None), None);

    let fallback = Snapshot {
        fetched_at: Some(100),
        models: vec![model("demo-free", true), model("paid-model", false)],
    };
    assert_eq!(
        select_paid_chat_model(&fallback, None).as_deref(),
        Some("paid-model")
    );

    let untrusted = "untrusted-remote-model\nsecret";
    let catalog_report = format_catalog_report("arbitrate/0.1.0", false, 3);
    let chat_report = format_chat_report(
        "arbitrate/0.1.0",
        2,
        &TurnDone {
            finish_reason: "stop".into(),
            input_tokens: 10,
            output_tokens: 2,
            cached_input_tokens: 0,
        },
    );
    assert!(!catalog_report.contains(untrusted));
    assert!(!chat_report.contains(untrusted));
    assert!(catalog_report.contains("model_free=false"));
    assert!(chat_report.contains("input_tokens=10"));

    let secret = "synthetic-opencode-secret";
    let status_summary = summarize_catalog_error(&CatalogError::HttpStatus {
        status: 403,
        body_prefix: format!("denied {secret}"),
    });
    assert_eq!(status_summary, "http status 403");
    assert!(!status_summary.contains(secret));
}

#[tokio::test]
#[ignore = "手动 OpenCode 在线资格验证，永不进 CI；必须使用 --release 并设 SEEK_SMOKE=1 与 OPENCODE_API_KEY 运行"]
async fn manual_opencode_catalog_and_ua_eligibility_smoke() {
    let ua = require_release_ua(cfg!(debug_assertions)).unwrap_or_else(|reason| panic!("{reason}"));
    let key = opencode_smoke_gate(
        std::env::var("SEEK_SMOKE").ok().as_deref(),
        std::env::var("OPENCODE_API_KEY").ok().as_deref(),
    )
    .expect("manual OpenCode smoke requires SEEK_SMOKE=1 and non-empty OPENCODE_API_KEY");

    let catalog_client = opencatalog::default_client(true).unwrap_or_else(|err| {
        panic!(
            "build catalog client failed: {}",
            summarize_catalog_error(&err)
        )
    });
    let snapshot = catalog_client.fetch(&key).await.unwrap_or_else(|err| {
        panic!(
            "live OpenCode catalogue fetch failed: {}",
            summarize_catalog_error(&err)
        )
    });
    let model = select_paid_chat_model(
        &snapshot,
        std::env::var("OPENCODE_SMOKE_MODEL").ok().as_deref(),
    )
    .expect("live OpenCode catalogue has no matching non-free chat-completions model");
    let model_in_builtin_table = OPENCODE_GO_MODELS.iter().any(|row| row.id == model);
    eprintln!(
        "{}",
        format_catalog_report(ua, model_in_builtin_table, snapshot.models.len())
    );

    let endpoint = Url::parse(OPENCODE_CHAT_ENDPOINT).expect("parse OpenCode chat endpoint");
    let transport = TransportClient::new(HeaderMap::new(), true)
        .unwrap_or_else(|err| panic!("build transport failed: {}", err.without_url()));
    let inner = OpenAiProvider::with_options(key, endpoint, transport, DEFAULT_REQUEST_TIMEOUT)
        .unwrap_or_else(|err| {
            panic!(
                "build OpenAI provider failed: {}",
                summarize_provider_error(&err)
            )
        });
    let provider = CompatibleProvider::new("opencode".into(), inner);

    let request = ChatRequest {
        model,
        messages: vec![Message {
            role: "user".into(),
            content: "Reply with a single word: ok".into(),
            tool_calls: Vec::new(),
            tool_call_id: String::new(),
            tool_name: String::new(),
        }],
        tools: Vec::new(),
        max_tokens: 16,
        session_id: "arbitrate-m14-manual-smoke".into(),
    };
    let (_tx, cancel) = watch::channel(false);
    let mut events = provider
        .chat_stream(&request, cancel)
        .await
        .unwrap_or_else(|err| {
            panic!(
                "live OpenCode chat_stream open failed: {}",
                summarize_provider_error(&err)
            )
        });

    let mut text = String::new();
    let mut done = None;
    while let Some(event) = events.recv().await {
        match event {
            Event::ErrorEvent(err) => {
                panic!(
                    "live OpenCode stream failed: {}",
                    summarize_provider_error(&err)
                )
            }
            Event::TextDelta(delta) => text.push_str(&delta),
            Event::TurnDone(turn) => done = Some(turn),
            Event::ToolCallDone(_) => {}
        }
    }
    let done = done.expect("live OpenCode stream closed without TurnDone");
    assert!(
        !text.trim().is_empty(),
        "live OpenCode stream returned empty text"
    );
    assert!(
        done.input_tokens > 0 || done.output_tokens > 0,
        "live OpenCode stream reported zero token usage"
    );
    eprintln!("{}", format_chat_report(ua, text.len(), &done));
}
