use std::time::Duration;

use arbitrate_core::config::PushWebhook;
use arbitrate_tools::{
    cancel::CancelSource,
    routines::webhook::{PushService, probe, validate},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

async fn request(stream: &mut TcpStream) -> (String, String) {
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        head.push_str(&line);
    }
    let len = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut body = vec![0; len];
    reader.read_exact(&mut body).await.unwrap();
    (head, String::from_utf8(body).unwrap())
}

async fn respond(stream: &mut TcpStream, status: u16) {
    stream
        .write_all(
            format!("HTTP/1.1 {status} Fixture\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
}

#[test]
fn invalid_targets_are_rejected_offline() {
    for (url, format) in [
        ("http://", "raw"),
        ("file:///local", ""),
        ("http://127.0.0.1", "unknown"),
    ] {
        assert!(
            validate(&PushWebhook {
                url: url.into(),
                format: format.into(),
                ..Default::default()
            })
            .is_err()
        );
    }
    assert!(PushService::new(&[PushWebhook::default()]).is_none());
    let empty_template = PushWebhook {
        url: "http://127.0.0.1".into(),
        format: "template".into(),
        ..Default::default()
    };
    assert!(validate(&empty_template).is_ok());
    assert!(PushService::new(&[empty_template]).is_none());
}

#[tokio::test]
async fn parallel_fanout_uses_wire_formats_and_exact_events() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let mut targets: Vec<_> = ["", "ntfy", "slack", "discord", "template"]
        .into_iter()
        .enumerate()
        .map(|(id, format)| PushWebhook {
            url: format!("{base}/{id}"),
            format: format.into(),
            template: r#"{"t":"{{title}}","b":"{{body}}","e":"{{event}}/{{event}}"}"#.into(),
            ..Default::default()
        })
        .collect();
    targets.push(PushWebhook {
        url: format!("{base}/nonmatch"),
        events: vec!["cron".into()],
        ..Default::default()
    });
    targets.push(PushWebhook::default());
    let service = PushService::new(&targets).unwrap();
    let (_source, cancel) = CancelSource::new();
    let task = tokio::spawn(service.dispatcher(cancel)(
        "cron.completed".into(),
        "Title".into(),
        "你好\n\"quoted\"".into(),
    ));

    // The server withholds every response until all targets have sent their requests.
    let mut streams = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..5 {
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(3), server.accept())
            .await
            .unwrap()
            .unwrap();
        let (head, body) = request(&mut stream).await;
        let path = head.split_whitespace().nth(1).unwrap();
        assert!(seen.insert(path.to_owned()));
        assert!(!head.contains("authorization:"));
        assert!(!head.contains("x-opencode-session:"));
        if path == "/1" {
            let head = head.to_ascii_lowercase();
            assert!(head.contains("title: title\r\n"));
            assert!(head.contains("tags: cron.completed\r\n"));
            assert_eq!(body, "你好\n\"quoted\"");
        } else {
            let expected = match path {
                "/0" => json!({"event":"cron.completed","title":"Title","body":"你好\n\"quoted\""}),
                "/2" => json!({"text":"Title\n你好\n\"quoted\""}),
                "/3" => json!({"content":"**Title**\n你好\n\"quoted\""}),
                "/4" => {
                    json!({"t":"Title","b":"你好\n\"quoted\"","e":"cron.completed/cron.completed"})
                }
                _ => panic!("unmatched target was contacted"),
            };
            assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), expected);
        }
        streams.push(stream);
    }
    for stream in &mut streams {
        respond(stream, 200).await;
    }
    task.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn dispatch_retries_server_errors_but_probe_does_not_retry() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = PushWebhook {
        url: format!("http://{}", server.local_addr().unwrap()),
        events: vec!["cron.failed".into()],
        ..Default::default()
    };
    let (_source, cancel) = CancelSource::new();
    let service = PushService::new(std::slice::from_ref(&target)).unwrap();
    let task = tokio::spawn(service.dispatcher(cancel.clone())(
        "cron.failed".into(),
        "Title".into(),
        "Body".into(),
    ));
    for status in [500, 400] {
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(2), server.accept())
            .await
            .unwrap()
            .unwrap();
        request(&mut stream).await;
        respond(&mut stream, status).await;
    }
    task.await.unwrap();
    let task = tokio::spawn(async move { probe(&target, &cancel).await });
    let (mut stream, _) = tokio::time::timeout(Duration::from_secs(2), server.accept())
        .await
        .unwrap()
        .unwrap();
    let (_, body) = request(&mut stream).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["title"], "arbitrate webhook test");
    assert_eq!(body["event"], "test");
    respond(&mut stream, 500).await;
    assert!(task.await.unwrap().unwrap_err().contains("500"));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn redirected_delivery_preserves_the_post_and_probe_reports_the_final_status() {
    for (redirect_status, final_status) in [(307, 204), (308, 204), (307, 503)] {
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let destination = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = PushWebhook {
            url: format!(
                "http://{}/original?token=fixture-secret",
                source.local_addr().unwrap()
            ),
            ..Default::default()
        };
        let (_source, cancel) = CancelSource::new();
        let task = if final_status == 204 {
            let service = PushService::new(&[target]).unwrap();
            let delivery =
                service.dispatcher(cancel)("cron.completed".into(), "Title".into(), "Body".into());
            tokio::spawn(async move {
                delivery.await;
                Ok(())
            })
        } else {
            tokio::spawn(async move { probe(&target, &cancel).await })
        };
        let (mut stream, _) = source.accept().await.unwrap();
        let (original_head, original_body) = request(&mut stream).await;
        assert!(original_head.starts_with("POST /original?token=fixture-secret HTTP/1.1"));
        let address = destination.local_addr().unwrap();
        stream
            .write_all(
                format!("HTTP/1.1 {redirect_status} Fixture\r\nLocation: http://{address}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
        let (mut redirected, _) =
            tokio::time::timeout(Duration::from_secs(2), destination.accept())
                .await
                .expect("the webhook must reach the redirect destination")
                .unwrap();
        let (head, body) = request(&mut redirected).await;
        assert!(head.starts_with("POST /final HTTP/1.1"));
        assert!(!head.to_ascii_lowercase().contains("referer:"));
        assert!(!head.contains("fixture-secret"));
        assert_eq!(body, original_body);
        respond(&mut redirected, final_status).await;
        let result = task.await.unwrap();
        if final_status == 204 {
            result.unwrap();
        } else {
            assert!(result.unwrap_err().contains("503"));
            assert!(
                tokio::time::timeout(Duration::from_millis(50), source.accept())
                    .await
                    .is_err()
            );
        }
    }
}

#[tokio::test]
async fn cancellation_interrupts_response_read_and_prevents_retry() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let service = PushService::new(&[PushWebhook {
        url: format!("http://{}", server.local_addr().unwrap()),
        ..Default::default()
    }])
    .unwrap();
    let (source, cancel) = CancelSource::new();
    let task = tokio::spawn(service.dispatcher(cancel)(
        "event".into(),
        "title".into(),
        "body".into(),
    ));
    let (mut stream, _) = tokio::time::timeout(Duration::from_secs(2), server.accept())
        .await
        .unwrap()
        .unwrap();
    request(&mut stream).await;
    stream
        .write_all(b"HTTP/1.1 200 Fixture\r\nContent-Length: 4\r\n\r\n")
        .await
        .unwrap();
    source.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn transport_failure_retries_once_and_invalid_templates_never_send() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = PushWebhook {
        url: format!("http://{}", server.local_addr().unwrap()),
        ..Default::default()
    };
    let invalid = PushWebhook {
        format: "template".into(),
        template: r#"{"title": {{title}}}"#.into(),
        ..config.clone()
    };
    let (_source, cancel) = CancelSource::new();
    assert!(
        probe(&invalid, &cancel)
            .await
            .unwrap_err()
            .contains("valid JSON")
    );
    let service = PushService::new(&[config, invalid]).unwrap();
    let send = tokio::spawn(service.dispatcher(cancel)(
        "event".into(),
        "plain text".into(),
        "body".into(),
    ));
    for _ in 0..2 {
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(2), server.accept())
            .await
            .unwrap()
            .unwrap();
        let (_, body) = request(&mut stream).await;
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap(),
            json!({"event":"event","title":"plain text","body":"body"})
        );
        // Drop the connection after reading the request, without an HTTP response.
    }
    send.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn probe_times_out_while_reading_a_stalled_success_response() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = PushWebhook {
        url: format!("http://{}", server.local_addr().unwrap()),
        ..Default::default()
    };
    let (_source, cancel) = CancelSource::new();
    let started = tokio::time::Instant::now();
    let task = tokio::spawn(async move { probe(&target, &cancel).await });
    let (mut stream, _) = tokio::time::timeout(Duration::from_secs(3), server.accept())
        .await
        .unwrap()
        .unwrap();
    request(&mut stream).await;
    stream
        .write_all(b"HTTP/1.1 200 Fixture\r\nContent-Length: 100\r\n\r\npartial")
        .await
        .unwrap();
    let error = tokio::time::timeout(Duration::from_secs(7), task)
        .await
        .expect("stalled body must be bounded by the request timeout")
        .unwrap()
        .unwrap_err();
    assert!(error.contains("timed out"));
    assert!(started.elapsed() >= Duration::from_millis(4900));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), server.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn dropping_dispatch_aborts_its_in_flight_targets() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let service = PushService::new(&[PushWebhook {
        url: format!("http://{}", server.local_addr().unwrap()),
        ..Default::default()
    }])
    .unwrap();
    let (_source, cancel) = CancelSource::new();
    let task = tokio::spawn(service.dispatcher(cancel)(
        "event".into(),
        "title".into(),
        "body".into(),
    ));
    let (mut stream, _) = tokio::time::timeout(Duration::from_secs(3), server.accept())
        .await
        .unwrap()
        .unwrap();
    request(&mut stream).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let mut buffer = [0];
    let closed = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer))
        .await
        .expect("managed target is cancelled alongside the dispatcher");
    assert!(matches!(closed, Ok(0) | Err(_)));
}
