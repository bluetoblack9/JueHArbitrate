mod web_support;

use arbitrate_core::paths::Paths;
use arbitrate_surfaces::controlplane::*;
use arbitrate_tools::cancel::CancelSource;
use http::StatusCode;
use serde_json::json;
use std::{fs, io::Read};
use web_support::*;

#[tokio::test]
async fn msg_and_binding_follow_the_selected_conversation() {
    let tmp = TempDir::new("msg");
    let paths = Paths::from_root(tmp.path());
    let mut server = start(&paths).await;
    let auth = [("Authorization", BEARER), ("X-Seek-Conversation", "Tab-1")];
    let msg = br#"{"text":" /projects "}"#;
    for _ in 0..2 {
        let out = request(server.addr, "POST", "/msg?conv=other", &auth, msg).await;
        assert_eq!(out.status, 202);
        assert_eq!(out.json(), json!({"ok":true}));
        assert_eq!(
            server.rx.try_recv().unwrap(),
            Inbound {
                conv: ConvID::new("web", "Tab-1").unwrap(),
                sender: "web".into(),
                text: " /projects ".into(),
                direct_at: true,
                event_id: String::new()
            }
        );
    }
    let state = request(server.addr, "GET", "/state", &auth, b"").await;
    assert_eq!(
        state.json(),
        json!({"bound":false,"project":"","session":""})
    );
    assert!(!paths.serve_bindings().exists());
    server.stop().await;
}

#[tokio::test]
async fn scope_token_lifecycle_restart_and_errors() {
    let tmp = TempDir::new("token");
    let paths = Paths::from_root(tmp.path());
    assert_eq!(DEFAULT_WEB_ADDR, "127.0.0.1:8790");
    let mut cfg = config(&paths);
    cfg.addr = "0.0.0.0:8790".into();
    let mut web = WebFrontend::new(cfg);
    assert!(web.rpc_registry_mut().is_ok());
    let (_, sig) = CancelSource::new();
    let err = web
        .run(sig.clone(), tokio::sync::mpsc::channel(1).0)
        .await
        .unwrap_err();
    assert!(err.0.contains("100.64.0.0/10"));
    assert!(!paths.serve_dir().exists());
    let mut cfg = config(&paths);
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    cfg.banner = Some(std::sync::Arc::new(std::sync::Mutex::new(Box::new(Log(
        log.clone(),
    )))));
    let s = launch(WebFrontend::new(cfg)).await;
    let tok = fs::read_to_string(paths.serve_web_token()).unwrap();
    assert_eq!(tok.len(), 48);
    assert_eq!(
        String::from_utf8(log.lock().unwrap().clone()).unwrap(),
        format!("web: up: http://127.0.0.1:0/?token={tok}\n")
    );
    let stream = events(s.addr, &format!("/events?token={tok}")).await;
    let held = s.web.clone();
    s.stop().await;
    drop(stream);
    let mut web = std::sync::Arc::try_unwrap(held).ok().unwrap();
    assert!(web.rpc_registry_mut().is_err());
    assert!(
        web.mount_voice(|_| async { panic!("late registration") })
            .is_err()
    );
    let s = launch(WebFrontend::new(config(&paths))).await;
    assert_eq!(
        request(s.addr, "GET", &format!("/state?token={tok}"), &[], b"")
            .await
            .status,
        200
    );
    s.stop().await;
    // Existing valid tokens may contain query delimiters, unlike generated hex.
    fs::write(paths.serve_web_token(), "0123456789abcdef+&#%").unwrap();
    let mut cfg = config(&paths);
    log.lock().unwrap().clear();
    cfg.banner = Some(std::sync::Arc::new(std::sync::Mutex::new(Box::new(Log(
        log.clone(),
    )))));
    let s = launch(WebFrontend::new(cfg)).await;
    let line = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    let path = line
        .trim_end()
        .strip_prefix("web: up: http://127.0.0.1:0")
        .unwrap();
    let exchange = request(s.addr, "GET", path, &[], b"").await;
    assert_eq!(exchange.status, 303);
    assert!(
        exchange.headers["set-cookie"]
            .to_str()
            .unwrap()
            .starts_with("seek_web_token=0123456789abcdef+&#%;")
    );
    s.stop().await;
    fs::write(paths.serve_web_token(), "bad").unwrap();
    let broken = WebFrontend::new(config(&paths));
    for _ in 0..2 {
        assert!(
            broken
                .run(sig.clone(), tokio::sync::mpsc::channel(1).0)
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(paths.serve_web_token()).unwrap(), "bad");
    }
}

#[tokio::test]
async fn exchange_host_gates_and_frozen_page() {
    let tmp = TempDir::new("auth");
    let s = start(&Paths::from_root(tmp.path())).await;
    let cookie = format!("seek_web_token={TOKEN}");
    let token_path = format!("/?token={TOKEN}");
    for path in [
        &token_path,
        "/events",
        "/state",
        "/msg",
        "/subagents",
        "/rpc",
        "/voice",
        "/unknown",
    ] {
        let r = request(
            s.addr,
            "GET",
            path,
            &[("Host", "localhost.example"), ("Authorization", BEARER)],
            b"",
        )
        .await;
        assert_eq!(r.status, 403);
        assert!(!r.headers.contains_key("set-cookie"));
        assert!(!r.headers.contains_key("content-security-policy"));
    }
    let r = request(s.addr, "GET", &token_path, &[], b"").await;
    assert_eq!(r.status, 303);
    assert_eq!(r.headers["location"], "/");
    assert_eq!(
        r.headers["set-cookie"],
        format!("{cookie}; Path=/; HttpOnly; SameSite=Lax")
    );
    assert!(!String::from_utf8_lossy(&r.body).contains(TOKEN));
    let html = include_bytes!("../../../assets/webfrontend.html");
    for path in ["/", "/?token=bad"] {
        let r = request(s.addr, "GET", path, &[], b"").await;
        assert_eq!(r.status, 200);
        assert!(!r.headers.contains_key("set-cookie"));
        assert_eq!(r.body, html);
        assert_eq!(r.headers["content-type"], "text/html; charset=utf-8");
        let page = String::from_utf8(r.body).unwrap();
        for sink in [
            ".innerHTML",
            ".outerHTML",
            "document.write(",
            "<script src=",
            "<link href=",
        ] {
            assert!(!page.contains(sink), "{sink}");
        }
    }
    let r = request(s.addr, "GET", "/", &[("Accept-Encoding", "gzip")], b"").await;
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(r.body.as_slice())
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded, html);
    assert_eq!(r.headers["content-encoding"], "gzip");
    let r = request(s.addr, "HEAD", "/", &[("Accept-Encoding", "gzip")], b"").await;
    assert!(!r.headers.contains_key("content-encoding"));
    let r = request(
        s.addr,
        "GET",
        "/state?token=",
        &[("Cookie", &cookie), ("Accept-Encoding", "gzip")],
        b"",
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(r.headers.contains_key("content-security-policy"));
    let state: serde_json::Value =
        serde_json::from_reader(flate2::read::GzDecoder::new(r.body.as_slice())).unwrap();
    assert_eq!(state, json!({"bound":false,"project":"","session":""}));
    assert_eq!(r.headers["content-encoding"], "gzip");
    assert_eq!(
        request(
            s.addr,
            "GET",
            "/state?token=wrong",
            &[("Cookie", &cookie), ("Authorization", BEARER)],
            b""
        )
        .await
        .status,
        401
    );
    assert_eq!(
        request(s.addr, "POST", "/voice", &[], b"").await.status,
        404
    );
    s.stop().await;
}

#[tokio::test]
async fn write_gate_before_method_conv_and_payload() {
    let tmp = TempDir::new("csrf");
    let mut s = start(&Paths::from_root(tmp.path())).await;
    let cookie = format!("seek_web_token={TOKEN}");
    let origin = format!("http://{}", s.addr);
    let text = br#"{"text":"hi"}"#;
    for (headers, expected) in [
        (vec![("X-Seek-Token", TOKEN)], 401),
        (vec![("Cookie", cookie.as_str())], 403),
        (vec![("Cookie", &cookie), ("Origin", "http://bad")], 403),
        (
            vec![
                ("Cookie", &cookie),
                ("Origin", &origin),
                ("X-Seek-Token", "wrong"),
            ],
            403,
        ),
        (vec![("Cookie", &cookie), ("Origin", &origin)], 202),
        (vec![("Cookie", &cookie), ("X-Seek-Token", TOKEN)], 202),
    ] {
        assert_eq!(
            request(s.addr, "POST", "/msg", &headers, text).await.status,
            expected
        );
        if expected == 202 {
            assert_eq!(s.rx.try_recv().unwrap().conv.as_str(), "web:default");
        }
    }
    let h = [("Authorization", BEARER)];
    for (method, path, body, code) in [
        ("GET", "/msg?conv=:", b"".as_slice(), 405),
        ("POST", "/msg?conv=x%2Fy", text, 400),
        ("POST", "/msg", br#"{"text":"  "}"#, 400),
        ("POST", "/msg", b"{", 400),
        ("POST", "/msg", b"{}", 400),
        ("POST", "/msg", b"null", 400),
    ] {
        assert_eq!(request(s.addr, method, path, &h, body).await.status, code);
    }
    let mixed = br#"{"text":"first","tEXt":"second"}{"text":"ignored"}"#;
    assert_eq!(request(s.addr, "POST", "/msg", &h, mixed).await.status, 202);
    assert_eq!(s.rx.try_recv().unwrap().text, "second");
    let exact = format!(r#"{{"text":"{}"}}"#, "x".repeat(65536 - 11));
    assert_eq!(exact.len(), 65536);
    assert_eq!(
        request(s.addr, "POST", "/msg", &h, exact.as_bytes())
            .await
            .status,
        202
    );
    s.rx.try_recv().unwrap();
    assert_eq!(
        request(s.addr, "POST", "/msg", &h, format!(" {exact}").as_bytes())
            .await
            .status,
        400
    );
    assert!(s.rx.try_recv().is_err());
    s.rx.close();
    assert_eq!(request(s.addr, "POST", "/msg", &h, text).await.status, 503);
    s.stop().await;
}

#[tokio::test]
async fn mounted_voice_shares_protection_and_preserves_upload() {
    let tmp = TempDir::new("voice");
    let paths = Paths::from_root(tmp.path());
    let mut web = frontend(&paths);
    web.mount_voice(|req| async move {
        use http_body_util::BodyExt;
        assert_eq!(req.headers()["X-Seek-Device"], "dev");
        assert_eq!(req.headers()["X-Seek-Voice-Event"], "event");
        let conv = WebFrontend::conversation(&req).unwrap();
        assert_eq!(conv.as_str(), "web:a");
        assert_eq!(
            &req.into_body().collect().await.unwrap().to_bytes()[..],
            b"audio"
        );
        (StatusCode::ACCEPTED, json!({"ok":true,"event":"event"}))
    })
    .unwrap();
    assert!(web.mount_voice(|_| async { panic!("duplicate") }).is_err());
    let s = launch(web).await;
    let cookie = format!("seek_web_token={TOKEN}");
    for (method, headers, status) in [
        ("POST", vec![], 401),
        ("POST", vec![("Cookie", cookie.as_str())], 403),
        (
            "POST",
            vec![("Host", "attacker.example"), ("Authorization", BEARER)],
            403,
        ),
        ("GET", vec![("Authorization", BEARER)], 405),
        (
            "POST",
            vec![
                ("Authorization", BEARER),
                ("X-Seek-Conversation", "a"),
                ("X-Seek-Device", "dev"),
                ("X-Seek-Voice-Event", "event"),
            ],
            202,
        ),
    ] {
        let r = request(s.addr, method, "/voice", &headers, b"audio").await;
        assert_eq!(r.status, status);
        if status == 202 {
            assert_eq!(r.json()["event"], "event");
        }
    }
    s.stop().await;
}

#[tokio::test]
async fn blocked_admission_ends_with_the_request_or_the_listener() {
    use std::sync::Arc;
    use tokio::{io::AsyncWriteExt, net::TcpStream, sync::mpsc, time::timeout};
    let tmp = TempDir::new("queue");
    let web = Arc::new(frontend(&Paths::from_root(tmp.path())));
    let (cancel, signal) = CancelSource::new();
    let (tx, mut rx) = mpsc::channel(1);
    let server = web.clone();
    let input = tx.clone();
    let task = tokio::spawn(async move { server.run(signal, input).await });
    let addr = timeout(LIMIT, web.listening_addr()).await.unwrap();
    let first = br#"{"text":"first"}"#;
    assert_eq!(
        request(addr, "POST", "/msg", &[("Authorization", BEARER)], first)
            .await
            .status,
        202
    );
    // Each pending owned permit holds a sender. Only this probe and Server remain when idle.
    let probe = &tx;
    let wait_for = |n| async move {
        timeout(LIMIT, async {
            while probe.strong_count() != n {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("request admission barrier")
    };
    for shutdown in [false, true] {
        let mut socket = TcpStream::connect(addr).await.unwrap();
        let body = r#"{"text":"late"}"#;
        socket.write_all(format!("POST /msg HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {BEARER}\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        wait_for(3).await;
        if shutdown {
            cancel.cancel();
            wait_for(1).await;
        } else {
            drop(socket);
            wait_for(2).await;
        }
    }
    timeout(LIMIT, task).await.unwrap().unwrap().unwrap();
    drop(tx);
    assert_eq!(rx.recv().await.unwrap().text, "first");
    assert!(rx.recv().await.is_none());
}

#[tokio::test]
async fn startup_distinguishes_scope_syntax_and_occupied_ports() {
    let tmp = TempDir::new("listen");
    let paths = Paths::from_root(tmp.path());
    let (_cancel, signal) = CancelSource::new();
    let mut cfg = config(&paths);
    cfg.addr = "192.168.20.1:bad".into();
    let web: std::sync::Arc<dyn Frontend> = std::sync::Arc::new(WebFrontend::new(cfg));
    let err = tokio::time::timeout(
        LIMIT,
        serve(
            signal.clone(),
            vec![web],
            |_, _| async { panic!("unexpected message") },
            ServeConfig::default(),
        ),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(exit_code(Some(&err)), 2);
    assert!(!paths.serve_dir().exists());
    let bound = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    for addr in [
        "127.0.0.1:noport".to_owned(),
        bound.local_addr().unwrap().to_string(),
    ] {
        let mut cfg = config(&paths);
        cfg.addr = addr.clone();
        let web = WebFrontend::new(cfg);
        let err = tokio::time::timeout(
            LIMIT,
            web.run(signal.clone(), tokio::sync::mpsc::channel(1).0),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(err.0.contains("listen") && err.0.contains(&addr));
    }
}

#[tokio::test]
async fn state_survives_restart_and_bad_bindings_are_never_repaired() {
    let tmp = TempDir::new("state");
    let paths = Paths::from_root(tmp.path());
    let s = start(&paths).await;
    let store = BindingStore::open_at(paths.serve_bindings());
    let long = "x".repeat(64);
    for native in ["default", &long] {
        store
            .put(Binding {
                conv_id: ConvID::new("web", native).unwrap(),
                project_path: tmp.path().to_str().unwrap().into(),
                session_id: native.into(),
                yolo: false,
                updated_at: 0,
            })
            .unwrap();
    }
    s.stop().await;
    let s = launch(WebFrontend::new(config(&paths))).await;
    let h = [("Authorization", BEARER)];
    for (path, sid) in [
        ("/state".to_owned(), "default"),
        (format!("/state?conv={long}&conv=no"), long.as_str()),
    ] {
        assert_eq!(
            request(s.addr, "GET", &path, &h, b"").await.json(),
            json!({"bound":true,"project":tmp.path(),"session":sid})
        );
    }
    assert_eq!(
        request(
            s.addr,
            "GET",
            "/state?conv=default",
            &[h[0], ("X-Seek-Conversation", "bad:id")],
            b""
        )
        .await
        .status,
        400
    );
    fs::write(paths.serve_bindings(), b"broken").unwrap();
    assert_eq!(request(s.addr, "GET", "/state", &h, b"").await.status, 500);
    assert_eq!(fs::read(paths.serve_bindings()).unwrap(), b"broken");
    s.stop().await;
}

#[tokio::test]
async fn first_message_is_accepted_before_chunked_upload_finishes() {
    use tokio::{io::AsyncWriteExt, net::TcpStream, time::timeout};

    let tmp = TempDir::new("first-value");
    let mut s = start(&Paths::from_root(tmp.path())).await;
    let mut io = TcpStream::connect(s.addr).await.unwrap();
    io.write_all(format!("POST /msg HTTP/1.1\r\nHost: {}\r\nAuthorization: {BEARER}\r\nTransfer-Encoding: chunked\r\n\r\n",s.addr).as_bytes()).await.unwrap();
    // The object spans chunks. Neither an inner object nor a quoted brace ends it.
    for part in [r#"{"extra":{"n":1},"text":"brace }"#, r#" and \"quote\""}"#] {
        io.write_all(format!("{:x}\r\n{part}\r\n", part.len()).as_bytes())
            .await
            .unwrap();
    }
    // No terminating zero-length chunk. Wait for admission, not an HTTP transport flush.
    let msg = timeout(std::time::Duration::from_secs(5), s.rx.recv())
        .await
        .expect("complete JSON should already be queued")
        .unwrap();
    assert_eq!(msg.text, r#"brace } and "quote""#);
    drop(io);
    s.stop().await;
}

#[tokio::test]
async fn existing_token_with_cookie_delimiters_can_be_exchanged_and_reused() {
    let tmp = TempDir::new("cookie-exchange");
    let paths = Paths::from_root(tmp.path());
    fs::create_dir_all(paths.serve_dir()).unwrap();
    let secret = "abcdefghijklmnop;中文\\\"";
    fs::write(paths.serve_web_token(), secret).unwrap();
    let s = launch(WebFrontend::new(config(&paths))).await;
    let entry = "/?token=abcdefghijklmnop%3B%E4%B8%AD%E6%96%87%5C%22";
    let response = request(s.addr, "GET", entry, &[], b"").await;
    assert_eq!(response.status, 303);
    assert_eq!(response.headers["location"], "/");
    let cookie = response.headers["set-cookie"].to_str().unwrap();
    let (pair, attrs) = cookie.split_once(';').unwrap();
    assert_eq!(attrs, " Path=/; HttpOnly; SameSite=Lax");
    assert_eq!(
        request(s.addr, "GET", "/state", &[("Cookie", pair)], b"")
            .await
            .status,
        200
    );
    assert_eq!(
        request(
            s.addr,
            "GET",
            "/state",
            &[("Cookie", "seek_web_token=abcdefghijklmnop")],
            b""
        )
        .await
        .status,
        401
    );
    assert_eq!(
        request(s.addr, "POST", "/msg", &[("Cookie", pair)], b"")
            .await
            .status,
        403
    );
    assert_eq!(fs::read_to_string(paths.serve_web_token()).unwrap(), secret);
    s.stop().await;
}

#[tokio::test]
async fn non_object_message_does_not_wait_for_more_chunks() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpStream,
        time::timeout,
    };
    let tmp = TempDir::new("bad-first-value");
    let mut s = start(&Paths::from_root(tmp.path())).await;
    let mut io = BufReader::new(TcpStream::connect(s.addr).await.unwrap());
    io.get_mut().write_all(format!("POST /msg HTTP/1.1\r\nHost: {}\r\nAuthorization: {BEARER}\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n[]\r\n",s.addr).as_bytes()).await.unwrap();
    let mut status = String::new();
    timeout(std::time::Duration::from_secs(5), io.read_line(&mut status))
        .await
        .expect("array cannot yield a message")
        .unwrap();
    assert!(status.starts_with("HTTP/1.1 400 "), "{status}");
    assert!(s.rx.try_recv().is_err());
    s.stop().await;
}
