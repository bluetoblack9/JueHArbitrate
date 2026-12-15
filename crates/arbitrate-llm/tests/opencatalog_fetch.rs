#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use arbitrate_llm::opencatalog::{CatalogClient, CatalogError, DEFAULT_MODELS_URL};
use arbitrate_llm::transport::TransportClient;
use mock_http::{MockHttp, Reply};
use reqwest::{Url, header::HeaderMap};

const KEY: &str = "fixture-catalog-key";
const VALID: &str =
    r#"{"data":[{"id":"fixture-model","type":"chat","api":{"chat-completions":{}}}]}"#;
const LIMIT: usize = 1 << 20;

fn client(server: &MockHttp, timeout: Duration) -> CatalogClient {
    let base = Url::parse(&format!("http://{}/fixture/go/v1", server.addr)).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-opencode-session", "must-not-send".parse().unwrap());
    CatalogClient::with_options(base, TransportClient::new(headers, false).unwrap(), timeout)
        .unwrap()
}

fn fixture_client(server: &MockHttp) -> CatalogClient {
    client(server, Duration::from_secs(5))
}

#[tokio::test]
async fn cancelled_refresh_skips_fetch_and_cache() {
    let server = MockHttp::start(vec![Reply::Json {
        status: 200,
        body: VALID.into(),
    }]);
    let client = fixture_client(&server);
    let catalog = arbitrate_llm::opencatalog::Catalogue::new();
    let result = catalog
        .refresh_until(&client, KEY, None, std::future::ready(()))
        .await
        .unwrap();
    assert_eq!(result, None);
    assert!(server.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sends_a_single_authenticated_get_with_catalog_headers() {
    assert_eq!(
        DEFAULT_MODELS_URL,
        "https://opencode.ai/inference/go/v1/models"
    );
    let server = MockHttp::start(vec![Reply::Json {
        status: 200,
        body: VALID.into(),
    }]);
    let snapshot = fixture_client(&server)
        .fetch(&format!(" {KEY} "))
        .await
        .unwrap();
    assert!(snapshot.fetched_at.is_some_and(|ts| ts > 0));
    assert_eq!(snapshot.models[0].id, "fixture-model");

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/fixture/go/v1/models");
    assert!(request.raw_body.is_empty());
    let values = |name| {
        request
            .headers
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.as_slice())
            .collect::<Vec<_>>()
    };
    let bearer = format!("Bearer {KEY}");
    let expected_ua = if cfg!(debug_assertions) {
        "arbitrate/dev"
    } else {
        concat!("arbitrate/", env!("CARGO_PKG_VERSION"))
    };
    assert_eq!(values("authorization"), [bearer.as_bytes()]);
    assert_eq!(values("accept"), [b"application/json"]);
    assert_eq!(values("user-agent"), [expected_ua.as_bytes()]);
    assert!(values("x-opencode-session").is_empty());
}

#[tokio::test]
async fn rejects_missing_or_invalid_key_before_sending() {
    let server = MockHttp::start(vec![]);
    let client = fixture_client(&server);
    for key in ["", "  "] {
        assert!(matches!(
            client.fetch(key).await,
            Err(CatalogError::MissingKey)
        ));
    }
    for key in [
        "synthetic\ninvalid",
        "synthetic invalid",
        "synthetic\tinvalid",
        "synthetic\u{7f}invalid",
        "synthetic\u{fffd}invalid",
    ] {
        let err = client.fetch(key).await.unwrap_err();
        assert!(matches!(err, CatalogError::RequestConfig), "key {key:?}");
        assert!(!format!("{err:?} {err}").contains("synthetic"));
    }
    assert!(server.requests.lock().unwrap().is_empty());
}

#[test]
fn validates_base_url_before_fetch() {
    for invalid in [
        "file:///fixture",
        "https://user:pass@example.test/v1",
        "https://example.test/v1?key=diagnostic-secret",
        "https://example.test/v1#fragment",
    ] {
        let transport = TransportClient::new(HeaderMap::new(), false).unwrap();
        let url = Url::parse(invalid).unwrap();
        assert!(matches!(
            CatalogClient::with_options(url, transport, Duration::from_secs(1)),
            Err(CatalogError::RequestConfig)
        ));
    }
}

#[tokio::test]
async fn retains_status_and_sanitizes_a_bounded_error_prefix() {
    let server = MockHttp::start(vec![
        Reply::Json {
            status: 403,
            body: format!("Access denied. Reflected {KEY} end."),
        },
        Reply::Json {
            status: 403,
            body: format!("{}{KEY}", "x".repeat(507)),
        },
        Reply::Truncated {
            status: 503,
            prefix: b"upstream unavailable".to_vec(),
            missing: 12,
        },
        Reply::Json {
            status: 403,
            body: format!("{}界tail", "x".repeat(511)),
        },
        Reply::Json {
            status: 403,
            body: format!("{}😀tail", "x".repeat(509)),
        },
        Reply::Json {
            status: 403,
            body: "Access denied; check proof".into(),
        },
        Reply::Truncated {
            status: 403,
            prefix: [b"Access \xff denied ".as_slice(), KEY.as_bytes()].concat(),
            missing: 0,
        },
    ]);
    let client = fixture_client(&server);
    for (expected_status, expected_body) in [
        (403, "Access denied. Reflected".to_owned()),
        (403, "x".repeat(507)),
        (503, "upstream unavailable".to_owned()),
        (403, "x".repeat(511)),
        (403, "x".repeat(509)),
        (403, "Access denied; check proof".to_owned()),
        (403, "Access \u{fffd} denied".to_owned()),
    ] {
        let err = client.fetch(KEY).await.unwrap_err();
        assert!(!format!("{err:?} {err}").contains(KEY));
        let CatalogError::HttpStatus {
            status,
            body_prefix,
        } = err
        else {
            panic!("expected HTTP status: {err:?}");
        };
        assert_eq!(status, expected_status);
        assert_eq!(body_prefix, expected_body);
        assert!(body_prefix.len() <= 512);
    }
    assert_eq!(server.requests.lock().unwrap().len(), 7);
}

#[tokio::test]
async fn redacts_json_escaped_bearer_echo() {
    let key = r#"fixture\with"quote"#;
    let body = serde_json::json!({"detail": key}).to_string();
    let unicode_escaped = format!(r#"{{"detail":"\u0066{}"}}"#, &KEY[1..]);
    let incomplete_escape = r#"{"detail":"safe \u006"#.to_owned();
    let non_json_escape_secret = format!(r#"{{"detail":"{}\x6bey"}}"#, &KEY[..KEY.len() - 3]);
    let server = MockHttp::start(vec![
        Reply::Json { status: 403, body },
        Reply::Json {
            status: 403,
            body: unicode_escaped,
        },
        Reply::Json {
            status: 403,
            body: incomplete_escape,
        },
        Reply::Json {
            status: 403,
            body: non_json_escape_secret,
        },
    ]);
    let client = fixture_client(&server);
    for (sent_key, expected) in [
        (key, r#"{"detail":""#),
        (KEY, r#"{"detail":""#),
        (KEY, r#"{"detail":"safe"#),
        (KEY, r#"{"detail":""#),
    ] {
        let err = client.fetch(sent_key).await.unwrap_err();
        let CatalogError::HttpStatus {
            status,
            body_prefix,
        } = err
        else {
            panic!("expected HTTP status error");
        };
        assert_eq!(status, 403);
        assert_eq!(body_prefix, expected);
    }
}

#[tokio::test]
async fn suppresses_percent_encoded_bearer_echoes() {
    let key = "fixture/key+name";
    for (body, expected_prefix) in [
        ("denied: fixture%2Fkey%2bname".into(), ""),
        (r#"{"detail":"fixture\u00252Fkey\u00252Bname"}"#.into(), ""),
        (format!("{}fixture%2Fkey%2Bname", "x".repeat(503)), ""),
        (
            format!(r#"{}fixture\u00252Fkey%2Bname"#, "x".repeat(498)),
            "",
        ),
        ("quota 20% complete".into(), "quota 20% complete"),
    ] {
        let server = MockHttp::start(vec![Reply::Json { status: 403, body }]);
        let err = fixture_client(&server).fetch(key).await.unwrap_err();
        let CatalogError::HttpStatus {
            status,
            body_prefix,
        } = err
        else {
            panic!("expected HTTP status error");
        };
        assert_eq!(status, 403);
        assert_eq!(body_prefix, expected_prefix);
    }
}

#[tokio::test]
async fn reports_timeouts_mid_body_disconnects_and_bad_json() {
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let delayed = MockHttp::start(vec![Reply::PausedHeaders {
        release: release.clone(),
    }]);
    let timed = client(&delayed, Duration::from_secs(1)).fetch(KEY).await;
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert!(matches!(timed, Err(CatalogError::Transport(err)) if err.is_timeout()));
    assert_eq!(delayed.requests.lock().unwrap().len(), 1);

    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let delayed = MockHttp::start(vec![Reply::PausedSse {
        first: VALID.into(),
        release: release.clone(),
    }]);
    let timed = client(&delayed, Duration::from_secs(1)).fetch(KEY).await;
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert!(matches!(timed, Err(CatalogError::Transport(err)) if err.is_timeout()));
    assert_eq!(delayed.requests.lock().unwrap().len(), 1);

    let server = MockHttp::start(vec![
        Reply::Truncated {
            status: 200,
            prefix: VALID.as_bytes().to_vec(),
            missing: 1,
        },
        Reply::Json {
            status: 200,
            body: format!(
                "{{\"data\":[{{\"id\":\"reflected\",\"type\":\"chat\",\"limit\":{{\"context\":\"{KEY}\"}}}}]}}"
            ),
        },
    ]);
    let client = fixture_client(&server);
    assert!(matches!(
        client.fetch(KEY).await,
        Err(CatalogError::Transport(_))
    ));
    let err = client.fetch(KEY).await.unwrap_err();
    assert!(matches!(err, CatalogError::Decode { .. }));
    assert!(!format!("{err:?} {err}").contains(KEY));
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn accepts_exact_limit_and_rejects_extra_bytes_even_after_valid_json() {
    let exactly = format!("{VALID}{}", " ".repeat(LIMIT - VALID.len()));
    let server = MockHttp::start(vec![
        Reply::Json {
            status: 200,
            body: exactly.clone(),
        },
        Reply::Json {
            status: 200,
            body: format!("{exactly} "),
        },
        // A chunked body exercises the limit when Content-Length is absent.
        Reply::Sse {
            chunks: vec![exactly, " ".into()],
            delay_ms: 0,
        },
    ]);
    let client = fixture_client(&server);
    assert_eq!(client.fetch(KEY).await.unwrap().models.len(), 1);
    for _ in 0..2 {
        assert!(matches!(
            client.fetch(KEY).await,
            Err(CatalogError::BodyTooLarge)
        ));
    }
    assert_eq!(server.requests.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn cancellation_stops_an_inflight_catalog_request() {
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let server = MockHttp::start(vec![Reply::PausedHeaders {
        release: release.clone(),
    }]);
    let client = fixture_client(&server);
    let cancelled = async {
        while server.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let result = arbitrate_llm::opencatalog::Catalogue::new()
        .refresh_until(&client, KEY, None, cancelled)
        .await;
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert_eq!(result.unwrap(), None);
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[test]
fn cancellation_after_fetch_waits_for_blocked_publication() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let server = MockHttp::start(vec![Reply::Json {
            status: 200,
            body: VALID.into(),
        }]);
        let client = fixture_client(&server);
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let hold = tokio::task::spawn_blocking(move || wait.blocking_recv());
        let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
        let catalog = arbitrate_llm::opencatalog::Catalogue::new();
        let refresh = tokio::spawn(async move {
            catalog
                .refresh_until(&client, KEY, None, async {
                    let _ = cancelled.await;
                })
                .await
        });
        // Dropping the cancellation future signals that fetch has finished. The
        // only blocking worker is still occupied, so publication cannot be done.
        let mut cancel = cancel;
        tokio::time::timeout(Duration::from_secs(5), cancel.closed())
            .await
            .unwrap();
        assert!(!refresh.is_finished());
        release.send(()).unwrap();
        hold.await.unwrap().unwrap();
        assert_eq!(refresh.await.unwrap().unwrap(), Some(1));
    });
}
