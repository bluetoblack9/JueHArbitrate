use std::time::Duration;

use arbitrate_tools::{
    cancel::CancelSource,
    mcp::{Client, Limits},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf},
    time::Instant,
};

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(2)
}

async fn read_request(lines: &mut BufReader<ReadHalf<DuplexStream>>) -> Value {
    let mut line = String::new();
    assert!(lines.read_line(&mut line).await.unwrap() > 0);
    serde_json::from_str(&line).unwrap()
}

#[tokio::test]
async fn initialize_notifies_before_discovery() {
    let (local, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(local);
    let client = Client::from_streams(read, write, Limits::default());
    let (read, mut write) = tokio::io::split(peer);
    let mut lines = BufReader::new(read);
    let server = async {
        let request = read_request(&mut lines).await;
        assert_eq!(request["id"], 1);
        assert_eq!(request["method"], "initialize");
        assert_eq!(
            request["params"],
            json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name":"arbitrate","version":env!("CARGO_PKG_VERSION")}})
        );
        write.write_all(br#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"fixture","version":"1"}}}
"#).await.unwrap();
        let notify = read_request(&mut lines).await;
        assert_eq!(notify["method"], "notifications/initialized");
        assert!(notify.get("id").is_none());
        let request = read_request(&mut lines).await;
        assert_eq!(request["method"], "tools/list");
        assert_eq!(request["params"], json!({}));
        write.write_all(br#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"sample","inputSchema":{"properties":{"z":{},"a":{}}}}]}}
"#).await.unwrap();
    };
    let caller = async {
        client.initialize(deadline(), None).await.unwrap();
        let tools = client.list_tools(deadline(), None).await.unwrap();
        assert_eq!(tools[0].description, "");
        assert_eq!(
            tools[0].input_schema.as_ref().unwrap().get(),
            r#"{"properties":{"z":{},"a":{}}}"#
        );
    };
    tokio::join!(server, caller);
    client.close().await.unwrap();
}

#[tokio::test]
async fn call_without_arguments_sends_object() {
    let (local, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(local);
    let client = Client::from_streams(read, write, Limits::default());
    let (read, mut write) = tokio::io::split(peer);
    let mut lines = BufReader::new(read);
    let server = async {
        let request = read_request(&mut lines).await;
        assert_eq!(request["method"], "tools/call");
        assert_eq!(request["params"], json!({"name":"raw","arguments":{}}));
        write.write_all(br#"{"jsonrpc":"2.0","method":"ping","id":1}
{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"first"},{"type":"image","data":"x"},{"type":"text","text":""},{"type":"text","text":"second"}]}}
"#).await.unwrap();
    };
    let caller = async {
        let result = client
            .call_tool("raw", None, deadline(), None)
            .await
            .unwrap();
        assert_eq!(result.text_content(), "first\nsecond");
    };
    tokio::join!(server, caller);
}

#[tokio::test]
async fn cancel_before_sending_writes_no_request() {
    let (local, mut peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(local);
    let client = Client::from_streams(read, write, Limits::default());
    let (source, cancel) = CancelSource::new();
    source.cancel();
    assert!(
        client
            .call_tool("raw", None, deadline(), Some(&cancel))
            .await
            .unwrap_err()
            .is_cancelled()
    );
    client.close().await.unwrap();
    let mut bytes = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut peer, &mut bytes)
        .await
        .unwrap();
    assert!(bytes.is_empty());
}

async fn respond(writer: &mut tokio::io::WriteHalf<DuplexStream>, id: &Value, result: Value) {
    let frame = json!({"jsonrpc":"2.0", "id": id, "result": result});
    writer
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .unwrap();
}

#[tokio::test]
async fn concurrent_calls_route_reordered_results_and_keep_rpc_errors() {
    let (local, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(local);
    let client = Client::from_streams(read, write, Limits::default());
    let (read, mut write) = tokio::io::split(peer);
    let mut lines = BufReader::new(read);
    let server = async {
        let a = read_request(&mut lines).await;
        let b = read_request(&mut lines).await;
        assert_ne!(a["id"], b["id"]);
        for request in [b, a] {
            let id = &request["id"];
            match request["params"]["name"].as_str().unwrap() {
                "text" => {
                    respond(
                        &mut write,
                        id,
                        json!({"content":[{"type":"text","text":"first"}]}),
                    )
                    .await
                }
                "error" => {
                    let error = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unknown tool"}});
                    write
                        .write_all(format!("{error}\n").as_bytes())
                        .await
                        .unwrap();
                }
                name => panic!("unexpected tool {name}"),
            }
        }
    };
    let (text, error, ()) = tokio::join!(
        client.call_tool("text", None, deadline(), None),
        client.call_tool("error", None, deadline(), None),
        server,
    );
    assert_eq!(text.unwrap().text_content(), "first");
    assert_eq!(
        error.unwrap_err().kind,
        arbitrate_tools::mcp::ErrorKind::Rpc {
            code: -32601,
            message: "unknown tool".into(),
        }
    );
}

#[tokio::test]
async fn cancelled_and_timed_out_calls_release_slots_and_ignore_late_responses() {
    use arbitrate_tools::mcp::ErrorKind;
    for cancelled in [true, false] {
        let (local, peer) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(local);
        let client = Client::from_streams(
            read,
            write,
            Limits {
                pending_requests: 1,
                ..Limits::default()
            },
        );
        let (read, mut write) = tokio::io::split(peer);
        let mut lines = BufReader::new(read);
        let (source, signal) = CancelSource::new();
        let first_deadline = if cancelled {
            deadline()
        } else {
            Instant::now() + Duration::from_millis(100)
        };
        let server = async {
            let first = read_request(&mut lines).await;
            assert_eq!(first["params"]["name"], "stalled");
            if cancelled {
                source.cancel();
            }
            let second = read_request(&mut lines).await;
            assert_eq!(second["params"]["name"], "live");
            respond(
                &mut write,
                &first["id"],
                json!({"content":[{"type":"text","text":"late"}]}),
            )
            .await;
            respond(
                &mut write,
                &second["id"],
                json!({"content":[{"type":"text","text":"in time"}]}),
            )
            .await;
        };
        let caller = async {
            let error = client
                .call_tool("stalled", None, first_deadline, Some(&signal))
                .await
                .unwrap_err();
            assert_eq!(
                error.kind,
                if cancelled {
                    ErrorKind::Cancelled
                } else {
                    ErrorKind::Timeout
                }
            );
            let result = client
                .call_tool("live", None, deadline(), None)
                .await
                .unwrap();
            assert_eq!(result.text_content(), "in time");
        };
        tokio::join!(server, caller);
    }
}

#[tokio::test]
async fn bad_frame_or_eof_wakes_all_pending_requests() {
    use arbitrate_tools::mcp::ErrorKind;
    for input in [b"".as_slice(), b"not JSON\n", &[b'x'; 257]] {
        let (local, peer) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(local);
        let client = Client::from_streams(
            read,
            write,
            Limits {
                frame_bytes: 256,
                ..Limits::default()
            },
        );
        let (read, mut write) = tokio::io::split(peer);
        let mut lines = BufReader::new(read);
        let server = async move {
            read_request(&mut lines).await;
            read_request(&mut lines).await;
            write.write_all(input).await.unwrap();
        };
        let (first, second, ()) = tokio::join!(
            client.call_tool("a", None, deadline(), None),
            client.call_tool("b", None, deadline(), None),
            server,
        );
        let first = first.unwrap_err();
        assert_eq!(first, second.unwrap_err());
        assert_eq!(first.stage, "read frame");
        if input.is_empty() {
            assert!(matches!(first.kind, ErrorKind::Transport(_)));
        } else if input.len() > 256 {
            assert_eq!(first.kind, ErrorKind::FrameTooLarge);
        } else {
            assert!(matches!(first.kind, ErrorKind::Protocol(_)));
        }
        client.close().await.unwrap();
    }
}

#[tokio::test]
async fn dropping_queued_future_frees_backpressure_capacity() {
    use arbitrate_tools::mcp::ErrorKind;
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    for (count, bytes) in [(1, 4096), (32, 170)] {
        let (local, mut peer) = tokio::io::duplex(1);
        let (read, write) = tokio::io::split(local);
        let client = Client::from_streams(
            read,
            write,
            Limits {
                queued_requests: count,
                queued_bytes: bytes,
                ..Limits::default()
            },
        );
        let writing = tokio::spawn({
            let client = client.clone();
            async move {
                client
                    .call_tool("writer_stalls", None, deadline(), None)
                    .await
            }
        });
        let mut first_byte = [0];
        tokio::time::timeout(
            Duration::from_secs(2),
            tokio::io::AsyncReadExt::read_exact(&mut peer, &mut first_byte),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&first_byte, b"{");

        let mut queued = Box::pin(client.call_tool("queued", None, deadline(), None));
        poll_fn(|cx| {
            assert!(queued.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        assert_eq!(
            client
                .call_tool("rejected", None, deadline(), None)
                .await
                .unwrap_err()
                .kind,
            ErrorKind::Backpressure
        );
        drop(queued);
        let mut another = Box::pin(client.call_tool("another", None, deadline(), None));
        poll_fn(|cx| {
            assert!(another.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        client.close().await.unwrap();
        assert_eq!(another.await.unwrap_err().kind, ErrorKind::Closed);
        assert_eq!(writing.await.unwrap().unwrap_err().kind, ErrorKind::Closed);
    }
}

#[tokio::test]
async fn timeout_during_partial_write_closes_connection() {
    use arbitrate_tools::mcp::ErrorKind;
    let (local, mut peer) = tokio::io::duplex(1);
    let (read, write) = tokio::io::split(local);
    let client = Client::from_streams(read, write, Limits::default());
    let first = async {
        client
            .call_tool(
                "writer_stalls",
                None,
                Instant::now() + Duration::from_millis(100),
                None,
            )
            .await
    };
    let witness = async {
        let mut first_byte = [0];
        tokio::io::AsyncReadExt::read_exact(&mut peer, &mut first_byte)
            .await
            .unwrap();
        assert_eq!(&first_byte, b"{");
    };
    let (first, ()) = tokio::join!(first, witness);
    assert_eq!(first.unwrap_err().kind, ErrorKind::Timeout);
    let mut tail = Vec::new();
    tokio::time::timeout(
        Duration::from_secs(2),
        tokio::io::AsyncReadExt::read_to_end(&mut peer, &mut tail),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!tail.contains(&b'\n'));
    assert!(
        matches!(client.call_tool("new_request", None, deadline(), None).await.unwrap_err().kind, ErrorKind::Transport(detail) if detail.contains("incomplete"))
    );
}

#[tokio::test]
async fn unsupported_initialize_version_closes_without_notification() {
    let (local, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(local);
    let client = Client::from_streams(read, write, Limits::default());
    let (read, mut write) = tokio::io::split(peer);
    let mut lines = BufReader::new(read);
    let server = async {
        let request = read_request(&mut lines).await;
        respond(&mut write, &request["id"], json!({
            "protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"other","version":"1"}
        })).await;
        let mut remaining = String::new();
        assert_eq!(lines.read_line(&mut remaining).await.unwrap(), 0);
    };
    let caller = async {
        let error = client.initialize(deadline(), None).await.unwrap_err();
        assert!(error.to_string().contains("2025-03-26"));
    };
    tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(server, caller);
    })
    .await
    .unwrap();
    client.close().await.unwrap();
}

#[tokio::test]
async fn writer_checks_cancelled_queued_request_before_the_caller_is_polled_again() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    let (local, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(local);
    let client = Client::from_streams(read, write, Limits::default());
    let (source, cancel) = CancelSource::new();
    let mut queued = Box::pin(client.call_tool("cancelled", None, deadline(), Some(&cancel)));
    poll_fn(|cx| {
        assert!(queued.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    source.cancel();

    let (read, mut write) = tokio::io::split(peer);
    let mut lines = BufReader::new(read);
    let server = async {
        let request = read_request(&mut lines).await;
        assert_eq!(request["params"]["name"], "live");
        respond(&mut write, &request["id"], json!({"content":[]})).await;
    };
    let (live, ()) = tokio::join!(client.call_tool("live", None, deadline(), None), server);
    live.unwrap();
    assert!(queued.await.unwrap_err().is_cancelled());
}
