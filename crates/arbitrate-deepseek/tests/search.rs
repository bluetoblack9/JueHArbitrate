#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::time::Duration;

use arbitrate_deepseek::{Client, Error, SearchRequest};
use mock_http::{MockHttp, Reply};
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
async fn search_uses_standalone_wire_and_preserves_ranked_fields() {
    let server = MockHttp::start(vec![
        json(429, "busy"),
        json(
            200,
            r#"{"results":[{"rerank_score":0.75,"title":"Result","url":"https://fixture.invalid/a","snippet":"short","summary":"long","content":"ignored","site_name":"Fixture","site_icon":null,"date":"2026-11-01T00:00:00Z","authority":4},{"title":"Unknown","authority":-1,"date":null}]}"#,
        ),
    ]);
    let (_tx, mut cancel) = watch::channel(false);
    let response = client(&server)
        .search(
            &SearchRequest {
                query: "site:fixture.invalid \"锈\"".into(),
                count: 2,
            },
            &mut cancel,
        )
        .await
        .unwrap();

    assert_eq!(response.results.len(), 2);
    let hit = &response.results[0];
    assert_eq!(hit.rerank_score, 0.75);
    assert_eq!(hit.title, "Result");
    assert_eq!(hit.url, "https://fixture.invalid/a");
    assert_eq!(hit.snippet, "short");
    assert_eq!(hit.summary, "long");
    assert!(hit.content.is_empty());
    assert_eq!(hit.site_name.as_deref(), Some("Fixture"));
    assert!(hit.site_icon.is_none());
    assert_eq!(hit.date.as_deref(), Some("2026-11-01T00:00:00Z"));
    assert_eq!(hit.authority, 4);
    assert_eq!(response.results[1].title, "Unknown");
    assert_eq!(response.results[1].rerank_score, 0.0);
    assert!(response.results[1].site_name.is_none());
    assert!(response.results[1].site_icon.is_none());
    assert_eq!(response.results[1].authority, -1);
    assert!(response.results[1].date.is_none());

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for sent in requests.iter() {
        for (name, expected) in [
            ("accept", "application/json"),
            ("content-type", "application/json"),
            ("authorization", "Bearer fixture-key"),
        ] {
            let values: Vec<_> = sent
                .headers
                .iter()
                .filter(|(header, _)| header == name)
                .map(|(_, value)| value.as_slice())
                .collect();
            assert_eq!(values, [expected.as_bytes()], "{name}");
        }
        assert_eq!(
            (sent.method.as_str(), sent.path.as_str()),
            ("POST", "/proxy/v1/tools/search")
        );
        assert_eq!(
            sent.raw_body,
            r#"{"query":"site:fixture.invalid \"锈\"","count":2}"#.as_bytes()
        );
    }
}

#[tokio::test]
async fn search_cancels_before_the_second_attempt() {
    use tokio::sync::mpsc;

    let server = MockHttp::start(vec![json(503, "busy"), json(200, "{}")]);
    let (entered, mut delay_started) = mpsc::unbounded_channel();
    let client = client(&server).with_sleeper(move |delay| {
        assert_eq!(delay, Duration::from_millis(500));
        entered.send(()).unwrap();
        std::future::pending()
    });
    let (sender, mut cancel) = watch::channel(false);
    let task = tokio::spawn(async move {
        client
            .search(
                &SearchRequest {
                    query: "锈".into(),
                    count: 0,
                },
                &mut cancel,
            )
            .await
    });

    tokio::time::timeout(Duration::from_secs(5), delay_started.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    sender.send(true).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn search_keeps_valid_dates_and_absent_dates() {
    let date = "2024-02-29T07:01:02.125+05:30";
    let response = serde_json::json!({
        "results": [{"date": date}, {"date": null}, {}]
    });
    let server = MockHttp::start(vec![json(200, &response.to_string())]);
    let (_sender, mut cancel) = watch::channel(false);
    let result = client(&server)
        .search(
            &SearchRequest {
                query: "锈".into(),
                count: 0,
            },
            &mut cancel,
        )
        .await
        .unwrap();
    let dates: Vec<_> = result
        .results
        .iter()
        .map(|hit| hit.date.as_deref())
        .collect();
    assert_eq!(dates, [Some(date), None, None]);
}

#[tokio::test]
async fn search_invalid_dates_use_the_decode_retry_budget() {
    let request = SearchRequest {
        query: "锈".into(),
        count: 0,
    };
    let (_sender, mut cancel) = watch::channel(false);
    for invalid in [
        serde_json::json!("unknown"),
        serde_json::json!("1900-02-29T00:00:00Z"),
        serde_json::json!("2024-01-01T00:00:00+24:00"),
        serde_json::json!("2024-01-01T00:00:00.Z"),
        serde_json::json!(123),
    ] {
        let body = serde_json::json!({"results": [{"date": invalid}]}).to_string();
        let server = MockHttp::start(vec![json(200, &body), json(200, &body)]);
        let Err(Error::Exhausted {
            attempts: 2,
            source,
        }) = client(&server).search(&request, &mut cancel).await
        else {
            panic!("expected two decode attempts for {body}");
        };
        assert!(matches!(*source, Error::Decode(_)));
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }
    let server = MockHttp::start(vec![
        json(200, r#"{"results":[{"date":"unknown"}]}"#),
        json(
            200,
            r#"{"results":[{"date":"2000-02-29t23:59:59.123456789012z"}]}"#,
        ),
    ]);
    let recovered = client(&server).search(&request, &mut cancel).await.unwrap();
    assert_eq!(
        recovered.results[0].date.as_deref(),
        Some("2000-02-29t23:59:59.123456789012z")
    );
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].raw_body, requests[1].raw_body);
}

#[tokio::test]
async fn search_validates_unicode_scalar_and_count_bounds_before_sending() {
    let server = MockHttp::start(vec![json(200, "{}")]);
    let client = client(&server);
    let (_sender, mut cancel) = watch::channel(false);
    let max_query = "锈🦀".repeat(64);
    for (query, count) in [
        (format!("{max_query}a"), 50),
        (String::new(), 1),
        ("锈".into(), -1),
        ("锈".into(), 51),
    ] {
        let err = client
            .search(&SearchRequest { query, count }, &mut cancel)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::RequestConfig(_)));
    }
    assert!(server.requests.lock().unwrap().is_empty());
    client
        .search(
            &SearchRequest {
                query: max_query.clone(),
                count: 50,
            },
            &mut cancel,
        )
        .await
        .unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].raw_body,
        format!(r#"{{"query":"{max_query}","count":50}}"#).as_bytes()
    );
}

#[tokio::test]
async fn search_omits_zero_count_and_normalizes_empty_results() {
    let server = MockHttp::start(vec![
        json(200, "{}"),
        json(200, r#"{"results":null}"#),
        json(200, r#"{"results":[]}"#),
    ]);
    let client = client(&server);
    let (_sender, mut cancel) = watch::channel(false);
    for count in [1, 0, 50] {
        let response = client
            .search(
                &SearchRequest {
                    query: " ".into(),
                    count,
                },
                &mut cancel,
            )
            .await
            .unwrap();
        assert!(response.results.is_empty());
    }
    let requests = server.requests.lock().unwrap();
    let bodies: Vec<_> = requests
        .iter()
        .map(|sent| sent.raw_body.as_slice())
        .collect();
    assert_eq!(
        bodies,
        [
            r#"{"query":" ","count":1}"#.as_bytes(),
            r#"{"query":" "}"#.as_bytes(),
            r#"{"query":" ","count":50}"#.as_bytes()
        ]
    );
}

#[tokio::test]
async fn search_retries_malformed_result_entries() {
    let server = MockHttp::start(vec![
        json(200, r#"{"results":[[]]}"#),
        json(200, r#"{"results":[{"site_name":"","site_icon":""}]}"#),
    ]);
    let (_sender, mut cancel) = watch::channel(false);
    let response = client(&server)
        .search(
            &SearchRequest {
                query: "锈".into(),
                count: 0,
            },
            &mut cancel,
        )
        .await
        .unwrap();
    assert_eq!(response.results.len(), 1);
    assert_eq!(response.results[0].site_name.as_deref(), Some(""));
    assert_eq!(response.results[0].site_icon.as_deref(), Some(""));
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].raw_body, requests[1].raw_body);
}

#[tokio::test]
async fn search_preserves_bad_request_without_retry() {
    let server = MockHttp::start(vec![json(400, "bad query"), json(200, "{}")]);
    let (_sender, mut cancel) = watch::channel(false);
    let error = client(&server)
        .search(
            &SearchRequest {
                query: "锈".into(),
                count: 0,
            },
            &mut cancel,
        )
        .await
        .unwrap_err();
    let Error::Api(error) = error else {
        panic!("expected an API error, got {error:?}");
    };
    assert_eq!(error.status, 400);
    assert_eq!(error.message, "status 400: bad query");
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}
