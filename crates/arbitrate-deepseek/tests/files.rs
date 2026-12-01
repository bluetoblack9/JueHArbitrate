#[allow(dead_code)]
#[path = "../../../tests/support/mock_http.rs"]
mod mock_http;

use std::future;
use std::time::Duration;

use arbitrate_deepseek::{Client, Error, FileObject, FileUploadRequest};
use mock_http::{MockHttp, Recorded, Reply};
use tokio::sync::{oneshot, watch};

const RESPONSE: &str = r#"{"id":"file-api-fixture","object":"file","bytes":5,"created_at":1700000000,"filename":"fixture.pdf","purpose":"text_recognition","page_count":3,"expires_at":1700003600}"#;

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
        future::ready(())
    })
}

fn upload() -> FileUploadRequest {
    FileUploadRequest {
        filename: "fixture.pdf".into(),
        data: vec![0, 255, b'\r', b'\n', 1],
        purpose: "text_recognition".into(),
    }
}

fn success() -> Reply {
    Reply::Json {
        status: 201,
        body: RESPONSE.into(),
    }
}

fn assert_upload(request: &Recorded) {
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/proxy/files");
    assert_eq!(
        request
            .headers
            .iter()
            .filter(|(name, _)| name == "authorization")
            .map(|(_, value)| value.as_slice())
            .collect::<Vec<_>>(),
        [b"Bearer fixture-key".as_slice()]
    );
    let (_, content_type) = request
        .headers
        .iter()
        .find(|(name, _)| name == "content-type")
        .unwrap();
    let boundary = std::str::from_utf8(content_type)
        .unwrap()
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let delimiter = format!("--{boundary}");
    let next = format!("\r\n{delimiter}");
    let mut body = request.raw_body.strip_prefix(delimiter.as_bytes()).unwrap();
    for (disposition, payload) in [
        (
            "form-data; name=\"purpose\"",
            b"text_recognition".as_slice(),
        ),
        (
            "form-data; name=\"file\"; filename=\"fixture.pdf\"",
            &[0, 255, b'\r', b'\n', 1],
        ),
    ] {
        body = body.strip_prefix(b"\r\n").unwrap();
        let header_end = body
            .windows(4)
            .position(|part| part == b"\r\n\r\n")
            .unwrap();
        let headers = std::str::from_utf8(&body[..header_end]).unwrap();
        assert!(
            headers
                .split("\r\n")
                .any(|line| line == format!("Content-Disposition: {disposition}"))
        );
        if disposition.contains("filename=") {
            assert!(headers.lines().any(|line| line.eq_ignore_ascii_case("content-type: application/octet-stream")));
        }
        body = body[header_end + 4..].strip_prefix(payload).unwrap();
        body = body.strip_prefix(next.as_bytes()).unwrap();
    }
    assert_eq!(body, b"--\r\n");
}

#[tokio::test]
async fn retries_multipart_with_purpose_before_the_unmodified_file_bytes() {
    let server = MockHttp::start(vec![
        Reply::Json {
            status: 503,
            body: "busy".into(),
        },
        success(),
    ]);
    let (_sender, mut cancel) = watch::channel(false);
    let file = client(&server)
        .upload_file(&upload(), &mut cancel)
        .await
        .unwrap();
    assert_eq!(file.id, "file-api-fixture");
    assert_eq!(file.object, "file");
    assert_eq!(file.bytes, 5);
    assert_eq!(file.created_at, 1_700_000_000);
    assert_eq!(file.filename, "fixture.pdf");
    assert_eq!(file.purpose, "text_recognition");
    assert_eq!(file.page_count, 3);
    assert_eq!(file.expires_at, 1_700_003_600);
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_upload(request);
    }
}

#[tokio::test]
async fn rejects_invalid_uploads_before_sending() {
    let server = MockHttp::start(vec![]);
    let client = client(&server);
    let (_sender, mut cancel) = watch::channel(false);
    for invalid in [
        FileUploadRequest {
            filename: String::new(),
            ..upload()
        },
        FileUploadRequest {
            data: Vec::new(),
            ..upload()
        },
        FileUploadRequest {
            data: vec![0; (100 << 20) + 1],
            ..upload()
        },
        FileUploadRequest {
            purpose: String::new(),
            ..upload()
        },
        FileUploadRequest {
            purpose: "Text_Recognition".into(),
            ..upload()
        },
    ] {
        assert!(matches!(
            client.upload_file(&invalid, &mut cancel).await,
            Err(Error::RequestConfig(_))
        ));
    }
    assert!(server.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_client_error_preserves_the_api_error_and_skips_retry() {
    let server = MockHttp::start(vec![Reply::Json {
        status: 400,
        body: r#"{"error":{"type":"bad_request","code":"unsupported_file","message":"Unsupported file"}}"#.into(),
    }]);
    let (_sender, mut cancel) = watch::channel(false);
    let Err(Error::Api(error)) = client(&server).upload_file(&upload(), &mut cancel).await else {
        panic!("expected an API error");
    };
    assert_eq!(error.status, 400);
    assert_eq!(error.code, "unsupported_file");
    assert_eq!(error.message, "Unsupported file");
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn accepts_the_exact_upload_limit_before_checking_cancellation() {
    let server = MockHttp::start(vec![]);
    let (_sender, mut cancel) = watch::channel(true);
    let request = FileUploadRequest {
        data: vec![0; 100 << 20],
        ..upload()
    };
    assert!(matches!(
        client(&server).upload_file(&request, &mut cancel).await,
        Err(Error::Cancelled)
    ));
    assert!(server.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rate_limit_is_retried_and_omitted_metadata_defaults() {
    let server = MockHttp::start(vec![
        Reply::Json {
            status: 429,
            body: "{}".into(),
        },
        Reply::Json {
            status: 200,
            body: r#"{"id":"file-minimal"}"#.into(),
        },
    ]);
    let (_sender, mut cancel) = watch::channel(false);
    let file = client(&server)
        .upload_file(&upload(), &mut cancel)
        .await
        .unwrap();
    assert_eq!(
        file,
        FileObject {
            id: "file-minimal".into(),
            object: String::new(),
            bytes: 0,
            created_at: 0,
            filename: String::new(),
            purpose: String::new(),
            page_count: 0,
            expires_at: 0,
        }
    );
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_upload(request);
    }
}

#[tokio::test]
async fn retries_an_interrupted_success_body_and_a_malformed_success_body() {
    for first in [
        Reply::Hangup,
        Reply::Truncated {
            status: 200,
            prefix: b"{".to_vec(),
            missing: 10,
        },
        Reply::Json {
            status: 200,
            body: "[".into(),
        },
    ] {
        let server = MockHttp::start(vec![first, success()]);
        let (_sender, mut cancel) = watch::channel(false);
        let file = client(&server)
            .upload_file(&upload(), &mut cancel)
            .await
            .unwrap();
        assert_eq!(file.page_count, 3);
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for request in requests.iter() {
            assert_upload(request);
        }
    }
}

#[tokio::test]
async fn two_invalid_success_responses_exhaust_the_decode_retry_budget() {
    for body in [
        r#"{"id":"file-fixture","page_count":null}"#,
        r#"{"id":"file-fixture","page_count":"3"}"#,
    ] {
        let reply = || Reply::Json {
            status: 200,
            body: body.into(),
        };
        let server = MockHttp::start(vec![reply(), reply(), success()]);
        let (_sender, mut cancel) = watch::channel(false);
        let Err(Error::Exhausted {
            attempts: 2,
            source,
        }) = client(&server).upload_file(&upload(), &mut cancel).await
        else {
            panic!("expected two decode attempts for {body}");
        };
        assert!(matches!(*source, Error::Decode(_)));
        assert_eq!(server.requests.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn cancelling_the_retry_delay_returns_a_bare_cancelled_error() {
    let server = MockHttp::start(vec![Reply::Hangup]);
    let (entered, entered_delay) = oneshot::channel();
    let entered = std::sync::Mutex::new(Some(entered));
    let client = client(&server).with_sleeper(move |delay| {
        assert_eq!(delay, Duration::from_millis(500));
        entered.lock().unwrap().take().unwrap().send(()).unwrap();
        future::pending()
    });
    let (sender, mut cancel) = watch::channel(false);
    let task = tokio::spawn(async move { client.upload_file(&upload(), &mut cancel).await });
    tokio::time::timeout(Duration::from_secs(5), entered_delay)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    sender.send(true).unwrap();
    assert!(matches!(task.await.unwrap(), Err(Error::Cancelled)));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}
