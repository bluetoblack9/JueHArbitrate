#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use arbitrate_core::types::Usage;
use arbitrate_deepseek::wire::EncodeError;
use arbitrate_deepseek::{Client, Error, FimRequest};
use mock_http::{MockHttp, Reply};
use std::time::Duration;
use tokio::sync::watch;

fn client(server: &MockHttp) -> Client {
    Client::with_options(
        "fixture-key".into(),
        format!("http://{}/proxy", server.addr).parse().unwrap(),
        Duration::from_secs(5),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
    .with_sleeper(|delay| {
        assert_eq!(delay, Duration::from_millis(500));
        std::future::ready(())
    })
}

fn json(status: u16, body: &str) -> Reply {
    Reply::Json {
        status,
        body: body.into(),
    }
}

#[tokio::test]
async fn fim_retries_identical_legacy_completion_payload() {
    let server = MockHttp::start(vec![
        json(503, "busy"),
        json(
            200,
            r#"{"id":"cmpl-fixture","object":"text_completion","choices":[{"index":1,"text":"fill","finish_reason":"stop"}],"usage":{"prompt_tokens":9,"completion_tokens":2,"total_tokens":11,"prompt_cache_hit_tokens":5,"prompt_cache_miss_tokens":4}}"#,
        ),
    ]);
    let request = FimRequest {
        prompt: "prefix".into(),
        suffix: "suffix".into(),
        max_tokens: 64,
        temperature: Some(0.0),
        stop: vec!["END".into()],
        ..FimRequest::default()
    };
    let (_tx, mut cancel) = watch::channel(false);
    let response = client(&server).fim(&request, &mut cancel).await.unwrap();
    assert_eq!(response.id, "cmpl-fixture");
    assert_eq!(response.object, "text_completion");
    assert_eq!(response.choices.len(), 1);
    assert_eq!(response.choices[0].index, 1);
    assert_eq!(response.choices[0].text, "fill");
    assert_eq!(response.choices[0].finish_reason, "stop");
    assert_eq!(
        response.usage,
        Usage {
            prompt_tokens: 9,
            completion_tokens: 2,
            total_tokens: 11,
            prompt_cache_hit_tokens: 5,
            prompt_cache_miss_tokens: 4,
        }
    );
    assert!(request.model.is_empty());
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for sent in requests.iter() {
        assert_eq!(
            (sent.method.as_str(), sent.path.as_str()),
            ("POST", "/proxy/beta/completions")
        );
        assert!(
            sent.headers
                .iter()
                .any(|(name, value)| name.eq_ignore_ascii_case("authorization")
                    && value == b"Bearer fixture-key")
        );
        assert_eq!(
            sent.raw_body,
            br#"{"model":"deepseek-flash","prompt":"prefix","suffix":"suffix","max_tokens":64,"temperature":0.0,"stop":["END"]}"#
        );
    }
}

#[tokio::test]
async fn fim_omits_empty_options_and_defaults_missing_response_fields() {
    let server = MockHttp::start(vec![json(
        200,
        r#"{"choices":[{"text":"fill"}],"usage":{"prompt_tokens":null}}"#,
    )]);
    let request = FimRequest {
        model: "custom-model".into(),
        prompt: " ".into(),
        ..FimRequest::default()
    };
    let (_tx, mut cancel) = watch::channel(false);
    let response = client(&server).fim(&request, &mut cancel).await.unwrap();
    assert!(response.id.is_empty());
    assert!(response.object.is_empty());
    assert_eq!(response.choices.len(), 1);
    assert_eq!(response.choices[0].index, 0);
    assert_eq!(response.choices[0].text, "fill");
    assert!(response.choices[0].finish_reason.is_empty());
    assert_eq!(response.usage, Usage::default());
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].raw_body,
        br#"{"model":"custom-model","prompt":" "}"#
    );
}

#[tokio::test]
async fn fim_rejects_empty_prompt_without_sending() {
    let server = MockHttp::start(vec![]);
    let (_tx, mut cancel) = watch::channel(false);
    let result = client(&server)
        .fim(&FimRequest::default(), &mut cancel)
        .await;
    assert!(matches!(result, Err(Error::RequestConfig(_))), "{result:?}");
    assert!(server.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fim_rejects_non_finite_temperatures_without_sending() {
    let server = MockHttp::start(vec![]);
    let client = client(&server);
    let (_tx, mut cancel) = watch::channel(false);
    for temperature in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let request = FimRequest {
            prompt: "prefix".into(),
            temperature: Some(temperature),
            ..FimRequest::default()
        };
        let result = client.fim(&request, &mut cancel).await;
        assert!(
            matches!(
                result,
                Err(Error::Encode(EncodeError::NonFinite("temperature")))
            ),
            "{result:?}"
        );
    }
    assert!(server.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fim_does_not_retry_unauthorized_response() {
    let server = MockHttp::start(vec![json(
        401,
        r#"{"error":{"type":"auth","code":"bad","message":"unauthorized"}}"#,
    )]);
    let request = FimRequest {
        prompt: "prefix".into(),
        ..FimRequest::default()
    };
    let (_tx, mut cancel) = watch::channel(false);
    let result = client(&server).fim(&request, &mut cancel).await;
    assert!(matches!(result, Err(Error::Api(error)) if error.status == 401));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn fim_exhausts_retries_for_non_object_choices() {
    let malformed = r#"{"choices":[["fill"]]}"#;
    let server = MockHttp::start(vec![json(200, malformed), json(200, malformed)]);
    let request = FimRequest {
        prompt: "prefix".into(),
        ..FimRequest::default()
    };
    let (_tx, mut cancel) = watch::channel(false);
    let result = client(&server).fim(&request, &mut cancel).await;
    assert!(
        matches!(result, Err(Error::Exhausted { attempts: 2, source }) if matches!(*source, Error::Decode(_)))
    );
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}
