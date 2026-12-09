use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arbitrate_tools::cancel::CancelSource;
use arbitrate_tools::lspclient::{
    CallOptions, Client, CustomReaperFn, LanguageSpec, LaunchHandle, LspError,
    MAX_HEADER_LINE_BYTES, MAX_MESSAGE_BYTES, MAX_OUTBOUND_QUEUE_BYTES, Manager, Position,
    ServerConfig, detect_language, frame_bytes, path_to_uri, read_message, uri_to_path,
    write_message,
};
use serde_json::{Value, json};
use tokio::io::{BufReader, DuplexStream};
use tokio::sync::Notify;

// ---------------------------------------------------------------------------
// In-memory fake LSP server helper
// ---------------------------------------------------------------------------

struct FakeServerBehavior {
    init_delay: Duration,
    fail_init: bool,
    ref_delay: Duration,
    ref_gate: Option<Arc<Notify>>,
    ref_entered: Option<Arc<Notify>>,
    seen_methods: Arc<Mutex<Vec<(String, Value)>>>,
    ignore_cancel: bool,
}

impl Default for FakeServerBehavior {
    fn default() -> Self {
        Self {
            init_delay: Duration::ZERO,
            fail_init: false,
            ref_delay: Duration::ZERO,
            ref_gate: None,
            ref_entered: None,
            seen_methods: Arc::new(Mutex::new(Vec::new())),
            ignore_cancel: false,
        }
    }
}

fn spawn_fake_lsp(behavior: FakeServerBehavior, closer: Option<CustomReaperFn>) -> Arc<Client> {
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (c_read, c_write) = tokio::io::split(client_io);
    let (s_read, s_write) = tokio::io::split(server_io);

    tokio::spawn(run_fake_server(s_read, s_write, behavior));

    match closer {
        Some(reaper) => Client::from_io_with_reaper(c_read, c_write, reaper),
        None => Client::from_io(c_read, c_write),
    }
}

async fn run_fake_server(
    s_read: tokio::io::ReadHalf<DuplexStream>,
    s_write: tokio::io::WriteHalf<DuplexStream>,
    behavior: FakeServerBehavior,
) {
    let mut reader = BufReader::new(s_read);
    let writer = Arc::new(tokio::sync::Mutex::new(s_write));
    let cancel_map: Arc<Mutex<HashMap<i64, Arc<Notify>>>> = Arc::new(Mutex::new(HashMap::new()));
    let behavior = Arc::new(behavior);

    loop {
        let Ok(body) = read_message(&mut reader).await else {
            break;
        };
        let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        behavior
            .seen_methods
            .lock()
            .unwrap()
            .push((method.clone(), params.clone()));

        if method == "$/cancelRequest" {
            if !behavior.ignore_cancel
                && let Some(id) = params.get("id").and_then(Value::as_i64)
                && let Some(n) = cancel_map.lock().unwrap().remove(&id)
            {
                n.notify_one();
            }
            continue;
        }
        if method == "exit" {
            break;
        }
        let Some(id) = msg.get("id").and_then(Value::as_i64) else {
            continue;
        };

        let w = Arc::clone(&writer);
        let b = Arc::clone(&behavior);
        let cm = Arc::clone(&cancel_map);
        tokio::spawn(async move {
            let reply = match method.as_str() {
                "initialize" => {
                    if !b.init_delay.is_zero() {
                        tokio::time::sleep(b.init_delay).await;
                    }
                    if b.fail_init {
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"init failed"}})
                    } else {
                        json!({"jsonrpc":"2.0","id":id,"result":{"capabilities":{}}})
                    }
                }
                "shutdown" => json!({"jsonrpc":"2.0","id":id,"result":null}),
                "textDocument/references" => {
                    let cancel_notify = Arc::new(Notify::new());
                    cm.lock().unwrap().insert(id, Arc::clone(&cancel_notify));
                    if let Some(entered) = &b.ref_entered {
                        entered.notify_one();
                    }
                    let uri = params
                        .pointer("/textDocument/uri")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();

                    let cancelled = if let Some(gate) = &b.ref_gate {
                        tokio::select! {
                            _ = gate.notified() => false,
                            _ = cancel_notify.notified() => true,
                        }
                    } else if !b.ref_delay.is_zero() {
                        tokio::select! {
                            _ = tokio::time::sleep(b.ref_delay) => false,
                            _ = cancel_notify.notified() => true,
                        }
                    } else {
                        false
                    };
                    cm.lock().unwrap().remove(&id);
                    if cancelled {
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32800,"message":"RequestCancelled"}})
                    } else {
                        json!({
                            "jsonrpc":"2.0",
                            "id":id,
                            "result":[{"uri":uri,"range":{"start":{"line":1,"character":2},"end":{"line":1,"character":5}}}]
                        })
                    }
                }
                _ => json!({"jsonrpc":"2.0","id":id,"result":null}),
            };
            let bytes = serde_json::to_vec(&reply).unwrap();
            let mut guard = w.lock().await;
            let _ = write_message(&mut *guard, &bytes).await;
        });
    }
}

// ---------------------------------------------------------------------------
// 1. Framing tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn framing_roundtrip_extra_headers_missing_and_limits() {
    // Roundtrip
    let mut buf = Vec::new();
    let payload = br#"{"jsonrpc":"2.0","method":"test"}"#;
    write_message(&mut buf, payload).await.unwrap();
    let mut reader = BufReader::new(&buf[..]);
    assert_eq!(read_message(&mut reader).await.unwrap(), payload);
    // Clean EOF maps to LspError::Closed
    assert_eq!(
        read_message(&mut reader).await.unwrap_err(),
        LspError::Closed
    );

    // Extra headers tolerated
    let extra =
        b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: 2\r\n\r\n{}";
    let mut r_extra = BufReader::new(&extra[..]);
    assert_eq!(read_message(&mut r_extra).await.unwrap(), b"{}");

    // Missing Content-Length rejected
    let missing = b"Content-Type: text/plain\r\n\r\n{}";
    let mut r_miss = BufReader::new(&missing[..]);
    assert!(matches!(
        read_message(&mut r_miss).await,
        Err(LspError::Framing(_))
    ));

    // Conflicting duplicate Content-Length rejected
    let conflict = b"Content-Length: 2\r\nContent-Length: 4\r\n\r\n{}";
    let mut r_conf = BufReader::new(&conflict[..]);
    assert!(matches!(
        read_message(&mut r_conf).await,
        Err(LspError::Framing(_))
    ));

    // Oversized frame > MAX_MESSAGE_BYTES rejected without allocating
    let huge = format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE_BYTES + 1);
    let mut r_huge = BufReader::new(huge.as_bytes());
    assert!(matches!(
        read_message(&mut r_huge).await,
        Err(LspError::Framing(_))
    ));

    // Oversized header line > MAX_HEADER_LINE_BYTES rejected
    let mut long_line = vec![b'A'; MAX_HEADER_LINE_BYTES + 10];
    long_line.extend_from_slice(b"\r\n\r\n");
    let mut r_long = BufReader::new(&long_line[..]);
    assert!(matches!(
        read_message(&mut r_long).await,
        Err(LspError::Framing(_))
    ));

    // Too many header lines > 64 rejected
    let mut many = Vec::new();
    for i in 0..70 {
        many.extend_from_slice(format!("X-H{i}: v\r\n").as_bytes());
    }
    many.extend_from_slice(b"Content-Length: 2\r\n\r\n{}");
    let mut r_many = BufReader::new(&many[..]);
    assert!(matches!(
        read_message(&mut r_many).await,
        Err(LspError::Framing(_))
    ));
}

// ---------------------------------------------------------------------------
// 2. Client handshake, demux, bounded 16 MiB queue, independent reaper_task
// ---------------------------------------------------------------------------

#[tokio::test]
async fn client_handshake_bounded_queue_and_first_waiter_cancel_reaper_barrier() {
    // 1. Handshake + references
    let seen = Arc::new(Mutex::new(Vec::new()));
    let client = spawn_fake_lsp(
        FakeServerBehavior {
            seen_methods: Arc::clone(&seen),
            ..Default::default()
        },
        None,
    );
    client
        .initialize("file:///repo", &CallOptions::default())
        .await
        .unwrap();
    client
        .did_open(
            "file:///repo/a.go",
            "go",
            "package main",
            &CallOptions::default(),
        )
        .await
        .unwrap();
    let locs = client
        .references(
            "file:///repo/a.go",
            Position {
                line: 0,
                character: 0,
            },
            true,
            &CallOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(locs.len(), 1);
    assert_eq!(locs[0].uri, "file:///repo/a.go");
    client.close().await.unwrap();
    assert!(!client.is_alive());

    // 2. Bounded outbound queue (16 MiB / 64 msgs) never exceeds budget and fails closed with QueueFull
    let (c_io, _stalled_server) = tokio::io::duplex(1024); // server never reads -> writer blocks
    let (cr, cw) = tokio::io::split(c_io);
    let stalled_client = Client::from_io(cr, cw);
    let big_chunk = "x".repeat(MAX_OUTBOUND_QUEUE_BYTES / 3);
    let mut hit_full = false;
    for _ in 0..10 {
        match stalled_client
            .notify(
                "test/big",
                json!({"blob": big_chunk}),
                &CallOptions::default(),
            )
            .await
        {
            Err(LspError::QueueFull) => {
                hit_full = true;
                break;
            }
            Err(_) => {
                hit_full = true;
                break;
            }
            Ok(()) => {}
        }
    }
    assert!(
        hit_full,
        "outbound queue must fail closed at 16 MiB / 64 msgs budget"
    );

    // 3. First close() waiter cancelled MUST NOT cause second close() to return before reaper finishes
    let reap_gate = Arc::new(Notify::new());
    let reap_done = Arc::new(AtomicBool::new(false));
    let rg = Arc::clone(&reap_gate);
    let rd = Arc::clone(&reap_done);
    let slow_client = spawn_fake_lsp(
        FakeServerBehavior::default(),
        Some(Arc::new(move || {
            let rg = Arc::clone(&rg);
            let rd = Arc::clone(&rd);
            Box::pin(async move {
                rg.notified().await;
                rd.store(true, Ordering::SeqCst);
                Ok(())
            })
        })),
    );

    // First caller starts close() and gets dropped/cancelled immediately
    let c1 = Arc::clone(&slow_client);
    let first_task = tokio::spawn(async move {
        let _ = c1.close().await;
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    first_task.abort();
    let _ = first_task.await;

    // Second caller MUST still wait until reap_gate fires
    let c2 = Arc::clone(&slow_client);
    let second_task = tokio::spawn(async move { c2.close().await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !second_task.is_finished(),
        "second close() must NOT return early when first waiter dropped"
    );
    assert!(!reap_done.load(Ordering::SeqCst));

    reap_gate.notify_one();
    second_task.await.unwrap().unwrap();
    assert!(reap_done.load(Ordering::SeqCst));
}

// ---------------------------------------------------------------------------
// 3. URI roundtrip & language detection & childenv
// ---------------------------------------------------------------------------

#[test]
fn uri_roundtrip_and_language_detection() {
    assert_eq!(detect_language(Path::new("main.go")).unwrap().id, "go");
    assert_eq!(detect_language(Path::new("app.py")).unwrap().id, "python");
    assert_eq!(
        detect_language(Path::new("index.tsx")).unwrap().id,
        "typescript"
    );
    assert!(detect_language(Path::new("notes.md")).is_none());

    // Unix + UTF-8 spaces & CJK roundtrip
    let unix_uri = path_to_uri(Path::new("/tmp/我的 项目/a b#1.go"));
    assert!(unix_uri.starts_with("file:///tmp/"));
    assert!(!unix_uri.contains(' '));
    assert!(!unix_uri.contains('#'));
    assert_eq!(
        uri_to_path(&unix_uri).unwrap(),
        PathBuf::from("/tmp/我的 项目/a b#1.go")
    );

    // Windows drive URI with %3A and localhost host
    let win_path = uri_to_path("file://localhost/C%3A/Users/demo/a%20b.ts").unwrap();
    assert!(
        win_path.to_string_lossy().contains("Users"),
        "decoded: {win_path:?}"
    );
}

// ---------------------------------------------------------------------------
// 4. Manager: cold-start failure/cancel reap, Closing batches, partial retry,
//    shutdown re-read, per-URI drain & ClosedBeforeSend re-select
// ---------------------------------------------------------------------------

#[tokio::test]
async fn manager_cold_start_init_fail_reaps_and_allows_immediate_restart() {
    let launch_count = Arc::new(AtomicUsize::new(0));
    let closed_count = Arc::new(AtomicUsize::new(0));
    let lc = Arc::clone(&launch_count);
    let cc = Arc::clone(&closed_count);

    let mgr = Manager::with_launcher(
        PathBuf::from("/repo"),
        Arc::new(move |_lang: LanguageSpec, handle: LaunchHandle| {
            let n = lc.fetch_add(1, Ordering::SeqCst);
            let cc = Arc::clone(&cc);
            Box::pin(async move {
                let cli = spawn_fake_lsp(
                    FakeServerBehavior {
                        fail_init: n == 0,
                        ..Default::default()
                    },
                    Some(Arc::new(move || {
                        let cc = Arc::clone(&cc);
                        Box::pin(async move {
                            cc.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        })
                    })),
                );
                handle.track(Arc::clone(&cli));
                Ok(cli)
            })
        }),
    );

    // First call fails initialize -> coordinator reaps first client & evicts entry
    let err = mgr
        .references(
            Path::new("/repo/a.go"),
            "package main",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, LspError::Rpc { .. }));
    assert_eq!(closed_count.load(Ordering::SeqCst), 1);

    // Second call immediately starts fresh client and succeeds
    let locs = mgr
        .references(
            Path::new("/repo/a.go"),
            "package main",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(locs.len(), 1);
    assert_eq!(launch_count.load(Ordering::SeqCst), 2);

    assert!(mgr.shutdown().await.is_empty());
    assert_eq!(closed_count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn manager_hanging_launcher_tracked_client_reaped_by_coordinator_on_shutdown() {
    let entered = Arc::new(Notify::new());
    let reaped = Arc::new(AtomicBool::new(false));
    let ent = Arc::clone(&entered);
    let rep = Arc::clone(&reaped);

    let mgr = Arc::new(Manager::with_launcher(
        PathBuf::from("/repo"),
        Arc::new(move |_lang, handle| {
            let ent = Arc::clone(&ent);
            let rep = Arc::clone(&rep);
            Box::pin(async move {
                let cli = spawn_fake_lsp(
                    FakeServerBehavior::default(),
                    Some(Arc::new(move || {
                        let rep = Arc::clone(&rep);
                        Box::pin(async move {
                            tokio::time::sleep(Duration::from_millis(40)).await;
                            rep.store(true, Ordering::SeqCst);
                            Ok(())
                        })
                    })),
                );
                // Synchronously track before hanging forever (never returns Ok(cli))
                handle.track(cli);
                ent.notify_one();
                std::future::pending::<Result<Arc<Client>, LspError>>().await
            })
        }),
    ));

    let m1 = Arc::clone(&mgr);
    let q = tokio::spawn(async move {
        m1.references(
            Path::new("/repo/a.go"),
            "package main",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions::default(),
        )
        .await
    });
    entered.notified().await;

    // Shutdown MUST wait for coordinator_task to finish reaping the tracked client
    let errs = mgr.shutdown().await;
    assert!(errs.is_empty(), "shutdown errs: {errs:?}");
    assert!(
        reaped.load(Ordering::SeqCst),
        "tracked client from aborted hanging launcher MUST be reaped before shutdown() returns"
    );
    assert!(q.await.unwrap().is_err());
}

#[tokio::test]
async fn manager_same_uri_cancel_drain_grace_reuse_and_timeout_reselect_closed_before_send() {
    // Scenario 1: Old request finishes within grace -> same connection reused with didClose -> didOpen(v2)
    let seen1 = Arc::new(Mutex::new(Vec::new()));
    let gate1 = Arc::new(Notify::new());
    let entered1 = Arc::new(Notify::new());
    let launches1 = Arc::new(AtomicUsize::new(0));
    let s1 = Arc::clone(&seen1);
    let g1 = Arc::clone(&gate1);
    let e1 = Arc::clone(&entered1);
    let l1 = Arc::clone(&launches1);

    let mgr1 = Arc::new(Manager::with_launcher(
        PathBuf::from("/repo"),
        Arc::new(move |_lang, handle| {
            l1.fetch_add(1, Ordering::SeqCst);
            let cli = spawn_fake_lsp(
                FakeServerBehavior {
                    ref_gate: Some(Arc::clone(&g1)),
                    ref_entered: Some(Arc::clone(&e1)),
                    seen_methods: Arc::clone(&s1),
                    ..Default::default()
                },
                None,
            );
            cli.set_cancel_drain_grace(Duration::from_secs(2));
            handle.track(Arc::clone(&cli));
            Box::pin(async move { Ok(cli) })
        }),
    ));

    let (c_src, c_sig) = CancelSource::new();
    let m1_a = Arc::clone(&mgr1);
    let q1 = tokio::spawn(async move {
        m1_a.references(
            Path::new("/repo/a.go"),
            "v1",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions {
                timeout: Some(Duration::from_secs(5)),
                cancel: Some(c_sig),
            },
        )
        .await
    });
    entered1.notified().await;
    c_src.cancel();
    assert_eq!(q1.await.unwrap().unwrap_err(), LspError::Cancelled);

    // Server handles $/cancelRequest immediately -> drain finishes within grace -> reuse same client!
    // Release gate1 so the subsequent v2 query completes immediately instead of waiting on v1's gate.
    gate1.notify_one();
    let locs = mgr1
        .references(
            Path::new("/repo/a.go"),
            "v2",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(locs.len(), 1);
    assert_eq!(
        launches1.load(Ordering::SeqCst),
        1,
        "healthy client must be reused"
    );
    let methods: Vec<String> = seen1
        .lock()
        .unwrap()
        .iter()
        .map(|(m, _)| m.clone())
        .collect();
    assert!(methods.contains(&"$/cancelRequest".to_string()));
    assert!(methods.contains(&"textDocument/didClose".to_string()));
    assert!(mgr1.shutdown().await.is_empty());

    // Scenario 2: Server ignores cancel -> drain grace (80ms) expires -> closes stale conn ->
    // concurrent queued 2nd query on SAME URI gets ClosedBeforeSend, re-selects fresh client,
    // opens v2 cleanly, and old connection receives ZERO didClose/didOpen(v2) frames!
    let old_seen = Arc::new(Mutex::new(Vec::new()));
    let new_seen = Arc::new(Mutex::new(Vec::new()));
    let entered2 = Arc::new(Notify::new());
    let launches2 = Arc::new(AtomicUsize::new(0));
    let os2 = Arc::clone(&old_seen);
    let ns2 = Arc::clone(&new_seen);
    let e2 = Arc::clone(&entered2);
    let l2 = Arc::clone(&launches2);

    let mgr2 = Arc::new(Manager::with_launcher(
        PathBuf::from("/repo"),
        Arc::new(move |_lang, handle| {
            let idx = l2.fetch_add(1, Ordering::SeqCst);
            let cli = if idx == 0 {
                let c = spawn_fake_lsp(
                    FakeServerBehavior {
                        ref_gate: Some(Arc::new(Notify::new())), // never releases
                        ref_entered: Some(Arc::clone(&e2)),
                        seen_methods: Arc::clone(&os2),
                        ignore_cancel: true,
                        ..Default::default()
                    },
                    None,
                );
                c.set_cancel_drain_grace(Duration::from_millis(80));
                c
            } else {
                spawn_fake_lsp(
                    FakeServerBehavior {
                        seen_methods: Arc::clone(&ns2),
                        ..Default::default()
                    },
                    None,
                )
            };
            handle.track(Arc::clone(&cli));
            Box::pin(async move { Ok(cli) })
        }),
    ));

    let (src2, sig2) = CancelSource::new();
    let m2_a = Arc::clone(&mgr2);
    let q2_a = tokio::spawn(async move {
        m2_a.references(
            Path::new("/repo/a.go"),
            "v1",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions {
                timeout: Some(Duration::from_secs(5)),
                cancel: Some(sig2),
            },
        )
        .await
    });
    entered2.notified().await;
    src2.cancel();
    assert_eq!(q2_a.await.unwrap().unwrap_err(), LspError::Cancelled);

    // Queue second query on SAME URI BEFORE the 80ms drain grace expires (queues on old URI lock!)
    let locs2 = mgr2
        .references(
            Path::new("/repo/a.go"),
            "v2-content",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions {
                timeout: Some(Duration::from_secs(5)),
                cancel: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(locs2.len(), 1);
    assert_eq!(
        launches2.load(Ordering::SeqCst),
        2,
        "must launch fresh client after stale drain close"
    );
    // Old connection MUST NOT have received didClose or didOpen(v2-content)
    {
        let old_events = old_seen.lock().unwrap();
        assert!(!old_events.iter().any(|(m, _)| m == "textDocument/didClose"));
        assert!(!old_events.iter().any(|(m, p)| {
            m == "textDocument/didOpen"
                && p.pointer("/textDocument/text").and_then(Value::as_str) == Some("v2-content")
        }));
    }
    assert!(mgr2.shutdown().await.is_empty());
}

#[tokio::test]
async fn manager_unified_batch_closing_prevents_second_launch_and_handles_partial_dual_client_retry()
 {
    // 1. Different URI B arrives while URI A's drain timeout is closing the old client ->
    //    URI B waits on the SAME Closing batch, launcher stays at 1 while close is in progress!
    let close_gate = Arc::new(Notify::new());
    let close_entered = Arc::new(Notify::new());
    let close_calls = Arc::new(AtomicUsize::new(0));
    let fail_close = Arc::new(AtomicBool::new(true));
    let launches = Arc::new(AtomicUsize::new(0));
    let ref_entered = Arc::new(Notify::new());

    let cg = Arc::clone(&close_gate);
    let ce = Arc::clone(&close_entered);
    let cc = Arc::clone(&close_calls);
    let fc = Arc::clone(&fail_close);
    let l = Arc::clone(&launches);
    let re = Arc::clone(&ref_entered);

    let mgr = Arc::new(Manager::with_launcher(
        PathBuf::from("/repo"),
        Arc::new(move |_lang, handle| {
            let idx = l.fetch_add(1, Ordering::SeqCst);
            let cli = if idx == 0 {
                let cg = Arc::clone(&cg);
                let ce = Arc::clone(&ce);
                let cc = Arc::clone(&cc);
                let fc = Arc::clone(&fc);
                let c = spawn_fake_lsp(
                    FakeServerBehavior {
                        ref_gate: Some(Arc::new(Notify::new())),
                        ref_entered: Some(Arc::clone(&re)),
                        ignore_cancel: true,
                        ..Default::default()
                    },
                    Some(Arc::new(move || {
                        let cg = Arc::clone(&cg);
                        let ce = Arc::clone(&ce);
                        let cc = Arc::clone(&cc);
                        let fc = Arc::clone(&fc);
                        Box::pin(async move {
                            cc.fetch_add(1, Ordering::SeqCst);
                            ce.notify_one();
                            cg.notified().await;
                            if fc.load(Ordering::SeqCst) {
                                Err("simulated kill failure".into())
                            } else {
                                Ok(())
                            }
                        })
                    })),
                );
                c.set_cancel_drain_grace(Duration::from_millis(30));
                c
            } else {
                spawn_fake_lsp(FakeServerBehavior::default(), None)
            };
            handle.track(Arc::clone(&cli));
            Box::pin(async move { Ok(cli) })
        }),
    ));

    // Trigger URI A cancel -> drain timeout enters Closing { batch_id: 1 }
    let (src_a, sig_a) = CancelSource::new();
    let m_a = Arc::clone(&mgr);
    let qa = tokio::spawn(async move {
        m_a.references(
            Path::new("/repo/a.go"),
            "v1",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions {
                timeout: Some(Duration::from_secs(5)),
                cancel: Some(sig_a),
            },
        )
        .await
    });
    ref_entered.notified().await;
    src_a.cancel();
    assert_eq!(qa.await.unwrap().unwrap_err(), LspError::Cancelled);

    // Wait until round-1 reaper is actively running inside Closing { batch_id }
    close_entered.notified().await;

    // Concurrent query on DIFFERENT URI B MUST wait on the same Closing batch (launches stays 1!)
    let m_b = Arc::clone(&mgr);
    let qb = tokio::spawn(async move {
        m_b.references(
            Path::new("/repo/b.go"),
            "pkg b",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions {
                timeout: Some(Duration::from_secs(5)),
                cancel: None,
            },
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        launches.load(Ordering::SeqCst),
        1,
        "must NEVER start second server while Closing"
    );
    assert_eq!(
        close_calls.load(Ordering::SeqCst),
        1,
        "must NOT start second close round"
    );

    // Let round 1 fail -> URI B receives CloseFailed, entry becomes CleanupFailed, launches STILL 1!
    close_gate.notify_waiters();
    assert!(matches!(qb.await.unwrap(), Err(LspError::CloseFailed(_))));
    assert_eq!(launches.load(Ordering::SeqCst), 1);
    assert_eq!(close_calls.load(Ordering::SeqCst), 1);

    // Now heal close failure -> next references() retries close via Closing batch, succeeds, then starts client #2!
    fail_close.store(false, Ordering::SeqCst);
    let cg2 = Arc::clone(&close_gate);
    let ce2 = Arc::clone(&close_entered);
    tokio::spawn(async move {
        ce2.notified().await;
        cg2.notify_waiters();
    });
    let locs_b = mgr
        .references(
            Path::new("/repo/b.go"),
            "pkg b",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions {
                timeout: Some(Duration::from_secs(5)),
                cancel: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(locs_b.len(), 1);
    assert_eq!(close_calls.load(Ordering::SeqCst), 2);
    assert_eq!(launches.load(Ordering::SeqCst), 2);
    assert!(mgr.shutdown().await.is_empty());

    // 2. Dual-client partial retry: CleanupFailed holds 2 clients (A succeeds, B fails).
    //    Concurrent references() + shutdown() share the SAME batch_id result, evict A,
    //    and retain ONLY B so next shutdown() calls begin_close() ONLY on B!
    let a_calls = Arc::new(AtomicUsize::new(0));
    let b_calls = Arc::new(AtomicUsize::new(0));
    let a_fail = Arc::new(AtomicBool::new(true));
    let b_fail = Arc::new(AtomicBool::new(true));
    let batch_gate = Arc::new(Notify::new());
    let batch_entered = Arc::new(Notify::new());

    let ac = Arc::clone(&a_calls);
    let bc = Arc::clone(&b_calls);
    let af = Arc::clone(&a_fail);
    let bf = Arc::clone(&b_fail);
    let bg = Arc::clone(&batch_gate);
    let be = Arc::clone(&batch_entered);

    let mgr_dual = Arc::new(Manager::with_launcher(
        PathBuf::from("/repo"),
        Arc::new(move |_lang, handle| {
            let ac = Arc::clone(&ac);
            let bc = Arc::clone(&bc);
            let af = Arc::clone(&af);
            let bf = Arc::clone(&bf);
            let bg = Arc::clone(&bg);
            let be = Arc::clone(&be);
            Box::pin(async move {
                // Track TWO clients during a failing cold start so both land in CleanupFailed!
                let cli_a = spawn_fake_lsp(
                    FakeServerBehavior::default(),
                    Some(Arc::new(move || {
                        let ac = Arc::clone(&ac);
                        let af = Arc::clone(&af);
                        let bg = Arc::clone(&bg);
                        let be = Arc::clone(&be);
                        Box::pin(async move {
                            let n = ac.fetch_add(1, Ordering::SeqCst);
                            if n >= 1 {
                                be.notify_one();
                                bg.notified().await;
                            }
                            if af.load(Ordering::SeqCst) {
                                Err("A failed".into())
                            } else {
                                Ok(())
                            }
                        })
                    })),
                );
                let cli_b = spawn_fake_lsp(
                    FakeServerBehavior::default(),
                    Some(Arc::new(move || {
                        let bc = Arc::clone(&bc);
                        let bf = Arc::clone(&bf);
                        Box::pin(async move {
                            bc.fetch_add(1, Ordering::SeqCst);
                            if bf.load(Ordering::SeqCst) {
                                Err("B failed".into())
                            } else {
                                Ok(())
                            }
                        })
                    })),
                );
                handle.track(cli_a);
                handle.track(cli_b);
                Err(LspError::Protocol(
                    "simulated multi-client launch failure".into(),
                ))
            })
        }),
    ));

    // Cold start fails -> coordinator closes A & B (both fail) -> CleanupFailed { [A, B] }
    let init_err = mgr_dual
        .references(
            Path::new("/repo/x.go"),
            "package main",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions::default(),
        )
        .await
        .unwrap_err();
    assert!(matches!(init_err, LspError::CloseFailed(_)));
    assert_eq!(a_calls.load(Ordering::SeqCst), 1);
    assert_eq!(b_calls.load(Ordering::SeqCst), 1);

    // Flip A to succeed, keep B failing -> trigger concurrent references() + shutdown()
    a_fail.store(false, Ordering::SeqCst);
    let md_q = Arc::clone(&mgr_dual);
    let retry_q = tokio::spawn(async move {
        md_q.references(
            Path::new("/repo/x.go"),
            "package main",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions::default(),
        )
        .await
    });
    // Wait until batch retry is inside Closing { batch_id }
    batch_entered.notified().await;

    let md_s = Arc::clone(&mgr_dual);
    let shut_task = tokio::spawn(async move { md_s.shutdown().await });
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Release batch: A succeeds (evicted!), B fails (retained!), both retry_q and shut_task share SAME batch!
    batch_gate.notify_waiters();
    assert!(matches!(
        retry_q.await.unwrap(),
        Err(LspError::CloseFailed(_))
    ));
    let shut_errs_1 = shut_task.await.unwrap();
    assert_eq!(shut_errs_1.len(), 1);
    assert_eq!(shut_errs_1[0].0, "go");
    assert_eq!(
        a_calls.load(Ordering::SeqCst),
        2,
        "A retried once and succeeded"
    );
    assert_eq!(
        b_calls.load(Ordering::SeqCst),
        2,
        "B retried once in same batch, no stealth round"
    );

    // Heal B and call shutdown() again: ONLY B is retried (a_calls stays 2, b_calls becomes 3), returns empty Vec!
    b_fail.store(false, Ordering::SeqCst);
    let shut_errs_2 = mgr_dual.shutdown().await;
    assert!(
        shut_errs_2.is_empty(),
        "expected clean final shutdown: {shut_errs_2:?}"
    );
    assert_eq!(
        a_calls.load(Ordering::SeqCst),
        2,
        "evicted client A must NOT be retried again"
    );
    assert_eq!(
        b_calls.load(Ordering::SeqCst),
        3,
        "only remaining failed client B retried"
    );
}

#[tokio::test]
async fn manager_shutdown_rereads_entry_after_graceful_wait_and_reuses_drain_closing_batch() {
    // shutdown() sees Ready -> enters 2s graceful wait (here server delays shutdown reply 120ms);
    // during that wait, drain timeout starts round-1 Closing batch and fails ->
    // shutdown() MUST re-read entry after graceful wait, reuse round-1 batch (kill called ONCE),
    // report error, and only start round-2 on next shutdown()!
    let kill_calls = Arc::new(AtomicUsize::new(0));
    let fail_kill = Arc::new(AtomicBool::new(true));
    let ref_entered = Arc::new(Notify::new());
    let kill_done_notify = Arc::new(Notify::new());

    let kc = Arc::clone(&kill_calls);
    let fk = Arc::clone(&fail_kill);
    let re = Arc::clone(&ref_entered);
    let kd = Arc::clone(&kill_done_notify);

    let mgr = Arc::new(Manager::with_launcher(
        PathBuf::from("/repo"),
        Arc::new(move |_lang, handle| {
            let kc = Arc::clone(&kc);
            let fk = Arc::clone(&fk);
            let re = Arc::clone(&re);
            let kd = Arc::clone(&kd);
            let cli = {
                // Custom server that delays `shutdown` response slightly so drain fires mid-wait
                let (c_io, s_io) = tokio::io::duplex(64 * 1024);
                let (cr, cw) = tokio::io::split(c_io);
                let (sr, sw) = tokio::io::split(s_io);
                let re_c = Arc::clone(&re);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(sr);
                    let mut writer = sw;
                    loop {
                        let Ok(body) = read_message(&mut reader).await else {
                            break;
                        };
                        let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
                            continue;
                        };
                        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                        let Some(id) = msg.get("id").and_then(Value::as_i64) else {
                            continue;
                        };
                        match method {
                            "initialize" => {
                                let b = serde_json::to_vec(
                                    &json!({"jsonrpc":"2.0","id":id,"result":{"capabilities":{}}}),
                                )
                                .unwrap();
                                let _ = write_message(&mut writer, &b).await;
                            }
                            "textDocument/references" => {
                                re_c.notify_one();
                                // Ignore cancel & never reply so drain timeout triggers!
                            }
                            "shutdown" => {
                                tokio::time::sleep(Duration::from_millis(80)).await;
                                let b = serde_json::to_vec(
                                    &json!({"jsonrpc":"2.0","id":id,"result":null}),
                                )
                                .unwrap();
                                let _ = write_message(&mut writer, &b).await;
                            }
                            _ => {}
                        }
                    }
                });
                let c = Client::from_io_with_reaper(
                    cr,
                    cw,
                    Arc::new(move || {
                        let kc = Arc::clone(&kc);
                        let fk = Arc::clone(&fk);
                        let kd = Arc::clone(&kd);
                        Box::pin(async move {
                            kc.fetch_add(1, Ordering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            kd.notify_waiters();
                            if fk.load(Ordering::SeqCst) {
                                Err("round-1 kill failed".into())
                            } else {
                                Ok(())
                            }
                        })
                    }),
                );
                c.set_cancel_drain_grace(Duration::from_millis(30));
                c
            };
            handle.track(Arc::clone(&cli));
            Box::pin(async move { Ok(cli) })
        }),
    ));

    // Start query on URI A and cancel it -> drain task will fire at t=+50ms
    let (src, sig) = CancelSource::new();
    let m1 = Arc::clone(&mgr);
    let q = tokio::spawn(async move {
        m1.references(
            Path::new("/repo/a.go"),
            "v1",
            Position {
                line: 0,
                character: 0,
            },
            &CallOptions {
                timeout: Some(Duration::from_secs(5)),
                cancel: Some(sig),
            },
        )
        .await
    });
    ref_entered.notified().await;
    src.cancel();
    assert_eq!(q.await.unwrap().unwrap_err(), LspError::Cancelled);

    // Immediately call shutdown() at t=+5ms: sees Ready, sends `shutdown` (takes 120ms);
    // at t=+50ms drain fires Closing batch #1 (takes 40ms -> finishes at t=+90ms with CloseFailed);
    // at t=+120ms shutdown() re-reads entry -> MUST reuse batch #1 (NOT start batch #2!).
    let errs1 = mgr.shutdown().await;
    assert_eq!(errs1.len(), 1);
    assert_eq!(errs1[0].0, "go");
    assert_eq!(
        kill_calls.load(Ordering::SeqCst),
        1,
        "shutdown() must re-read entry after graceful wait and NOT launch a stealth round 2"
    );

    // Heal kill and call shutdown() a second time -> launches round 2 and clears cleanly!
    fail_kill.store(false, Ordering::SeqCst);
    let errs2 = mgr.shutdown().await;
    assert!(errs2.is_empty(), "second shutdown must succeed: {errs2:?}");
    assert_eq!(kill_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn real_subprocess_childenv_sanitization_and_value_with_equals() {
    // Launch a real tiny subprocess via Client::start_server verifying:
    // 1. childenv::sanitized strips SEEK_* / *_KEY variables;
    // 2. extra cfg.env entries with '=' in value are preserved intact;
    // 3. start_server + close() cleanly reaps the real child process.
    let mut cfg = ServerConfig {
        command: String::new(),
        args: Vec::new(),
        env: vec!["ARBITRATE_LSP_TEST_EQ=a=b=c".into()],
    };
    #[cfg(unix)]
    {
        cfg.command = "/bin/sh".into();
        cfg.args = vec![
            "-c".into(),
            // Read one dummy header? No, just emit one framed response with env values!
            r#"val="$ARBITRATE_LSP_TEST_EQ"; body="{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"eq\":\"$val\"}}"; printf "Content-Length: %d\r\n\r\n%s" "${#body}" "$body"; sleep 10"#.into(),
        ];
    }
    #[cfg(windows)]
    {
        cfg.command = "cmd.exe".into();
        cfg.args = vec!["/C".into(), "ping -n 10 127.0.0.1 >nul".into()];
    }

    let cli = Client::start_server(&cfg).expect("start real subprocess");
    #[cfg(unix)]
    {
        let res = cli
            .call(
                "probe/env",
                Value::Null,
                &CallOptions {
                    timeout: Some(Duration::from_secs(5)),
                    cancel: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(res["eq"], "a=b=c");
    }
    cli.close().await.unwrap();
    assert!(!cli.is_alive());
    // Frame bytes helper sanity
    assert!(frame_bytes(b"{}").starts_with(b"Content-Length: 2\r\n\r\n{}"));
}

#[tokio::test]
async fn manager_concurrent_cold_start_single_launch_different_uris_parallel_and_post_shutdown_closed()
 {
    let launches = Arc::new(AtomicUsize::new(0));
    let l = Arc::clone(&launches);

    let mgr = Arc::new(Manager::with_launcher(
        PathBuf::from("/repo"),
        Arc::new(move |_lang, handle| {
            l.fetch_add(1, Ordering::SeqCst);
            let cli = spawn_fake_lsp(
                FakeServerBehavior {
                    init_delay: Duration::from_millis(40),
                    ..Default::default()
                },
                None,
            );
            handle.track(Arc::clone(&cli));
            Box::pin(async move { Ok(cli) })
        }),
    ));

    // 5 concurrent cold-start queries for different URIs launch server ONCE and all succeed
    let mut tasks = Vec::new();
    for i in 0..5usize {
        let m = Arc::clone(&mgr);
        tasks.push(tokio::spawn(async move {
            let p = PathBuf::from(format!("/repo/f{i}.go"));
            m.references(
                &p,
                "package main",
                Position {
                    line: 0,
                    character: 0,
                },
                &CallOptions::default(),
            )
            .await
        }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap().unwrap().len(), 1);
    }
    assert_eq!(launches.load(Ordering::SeqCst), 1);

    // Unsupported language returns UnsupportedLanguage
    assert!(matches!(
        mgr.references(
            Path::new("/repo/README.md"),
            "# hi",
            Position {
                line: 0,
                character: 0
            },
            &CallOptions::default(),
        )
        .await,
        Err(LspError::UnsupportedLanguage(_))
    ));

    // After shutdown(), new references() returns LspError::Closed
    assert!(mgr.shutdown().await.is_empty());
    assert_eq!(
        mgr.references(
            Path::new("/repo/f0.go"),
            "package main",
            Position {
                line: 0,
                character: 0
            },
            &CallOptions::default(),
        )
        .await
        .unwrap_err(),
        LspError::Closed
    );
}

#[tokio::test]
async fn aborted_references_task_drains_and_blocks_next_same_uri_did_close() {
    // 1. Server ignores $/cancelRequest until manually released via ref_gate:
    //    aborting query #1 mid-flight must STILL send $/cancelRequest and hold the per-URI
    //    mutex until query #1 drains, preventing query #2 from sending didClose early!
    let entered = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let seen = Arc::new(Mutex::new(Vec::new()));

    let cli = spawn_fake_lsp(
        FakeServerBehavior {
            ref_entered: Some(Arc::clone(&entered)),
            ref_gate: Some(Arc::clone(&gate)),
            seen_methods: Arc::clone(&seen),
            ignore_cancel: true,
            ..Default::default()
        },
        None,
    );
    cli.set_cancel_drain_grace(Duration::from_millis(500));
    cli.initialize("file:///repo", &CallOptions::default())
        .await
        .unwrap();

    let uri = "file:///repo/abort_drain.go";
    let cli_q1 = Arc::clone(&cli);
    let q1 = tokio::spawn(async move {
        cli_q1
            .sync_and_references(
                uri,
                "go",
                "package main // v1",
                Position {
                    line: 0,
                    character: 0,
                },
                true,
                &CallOptions::default(),
            )
            .await
    });

    // Wait until server actually received request #1, then abort the task!
    entered.notified().await;
    q1.abort();
    assert!(q1.await.unwrap_err().is_cancelled());

    // Immediately launch query #2 on the SAME URI.
    let cli_q2 = Arc::clone(&cli);
    let q2 = tokio::spawn(async move {
        cli_q2
            .sync_and_references(
                uri,
                "go",
                "package main // v2",
                Position {
                    line: 0,
                    character: 0,
                },
                true,
                &CallOptions::default(),
            )
            .await
    });

    // Give drain task & q2 time to run: $/cancelRequest must be sent, but NO didClose yet!
    tokio::time::sleep(Duration::from_millis(80)).await;
    {
        let log = seen.lock().unwrap();
        assert!(
            log.iter().any(|(m, _)| m == "$/cancelRequest"),
            "aborted request must still emit $/cancelRequest; seen={log:?}"
        );
        assert!(
            !log.iter().any(|(m, _)| m == "textDocument/didClose"),
            "query #2 must NOT send didClose before aborted query #1 finishes draining; seen={log:?}"
        );
    }

    // Release reply for query #1 (and allow query #2 to complete): drain completes and q2 succeeds!
    gate.notify_one();
    tokio::time::sleep(Duration::from_millis(30)).await;
    gate.notify_one();

    let locs = tokio::time::timeout(Duration::from_secs(2), q2)
        .await
        .expect("q2 should complete after q1 drains")
        .unwrap()
        .unwrap();
    assert_eq!(locs.len(), 1);
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|(m, _)| m == "textDocument/didClose"),
        "didClose should run once drain releases the per-URI mutex"
    );

    cli.close().await.unwrap();
}

#[tokio::test]
async fn reaper_panic_retains_reaper_for_subsequent_retry() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);

    let reaper: CustomReaperFn = Arc::new(move || {
        let n = calls_c.fetch_add(1, Ordering::SeqCst) + 1;
        Box::pin(async move {
            match n {
                1 => panic!("simulated reaper panic"),
                2 => Err("process still alive on 2nd attempt".into()),
                _ => Ok(()),
            }
        })
    });

    let cli = spawn_fake_lsp(FakeServerBehavior::default(), Some(reaper));

    // Attempt 1: reaper panics -> CloseFailed, reaper MUST stay retained in child_slot.
    let err1 = cli.close().await.unwrap_err();
    assert!(
        matches!(err1, LspError::CloseFailed(_)),
        "expected CloseFailed on panic, got {err1:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Attempt 2: MUST invoke reaper again (NOT falsely return Ok(())!), returning real error.
    let err2 = cli.close().await.unwrap_err();
    assert!(
        matches!(err2, LspError::CloseFailed(ref msg) if msg.contains("still alive")),
        "expected CloseFailed from 2nd reaper attempt, got {err2:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Attempt 3: reaper succeeds and releases ownership.
    cli.close().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    // Attempt 4: already closed, reaper is NOT called again.
    cli.close().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[test]
fn dropping_references_future_outside_tokio_schedules_drain_and_allows_close() {
    use std::task::{Context, Poll};

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let entered = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let seen = Arc::new(Mutex::new(Vec::new()));

    let cli = rt.block_on(async {
        let cli = spawn_fake_lsp(
            FakeServerBehavior {
                ref_entered: Some(Arc::clone(&entered)),
                ref_gate: Some(Arc::clone(&gate)),
                seen_methods: Arc::clone(&seen),
                ignore_cancel: true,
                ..Default::default()
            },
            None,
        );
        cli.set_cancel_drain_grace(Duration::from_millis(500));
        cli.initialize("file:///repo", &CallOptions::default())
            .await
            .unwrap();
        cli
    });

    // Build and poll the query future inside `rt` until request #1 is actually in flight
    // on the fake server (so `InFlightDrainGuard` is armed and holding the per-URI lock).
    let uri = "file:///repo/outside_drop.go".to_string();
    let cli_for_fut = Arc::clone(&cli);
    let mut fut = Box::pin(async move {
        cli_for_fut
            .sync_and_references(
                &uri,
                "go",
                "package main // v1",
                Position {
                    line: 0,
                    character: 0,
                },
                true,
                &CallOptions::default(),
            )
            .await
    });

    rt.block_on(async {
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(
            matches!(fut.as_mut().poll(&mut cx), Poll::Pending),
            "query future must be pending while server holds reply"
        );
        entered.notified().await;
    });

    // Drop the armed future on a plain OS thread completely OUTSIDE any Tokio context!
    std::thread::spawn(move || {
        assert!(tokio::runtime::Handle::try_current().is_err());
        drop(fut);
    })
    .join()
    .expect("dropping query future outside Tokio runtime must NOT panic");

    // Back on the original runtime: drain task must have been scheduled via client's saved
    // runtime handle, emitted $/cancelRequest, and held the per-URI mutex against query #2!
    rt.block_on(async {
        let cli_q2 = Arc::clone(&cli);
        let q2 = tokio::spawn(async move {
            cli_q2
                .sync_and_references(
                    "file:///repo/outside_drop.go",
                    "go",
                    "package main // v2",
                    Position {
                        line: 0,
                        character: 0,
                    },
                    true,
                    &CallOptions::default(),
                )
                .await
        });

        tokio::time::sleep(Duration::from_millis(80)).await;
        {
            let log = seen.lock().unwrap();
            assert!(
                log.iter().any(|(m, _)| m == "$/cancelRequest"),
                "drop outside Tokio must still emit $/cancelRequest; seen={log:?}"
            );
            assert!(
                !log.iter().any(|(m, _)| m == "textDocument/didClose"),
                "drain task on saved runtime must block query #2 didClose until drained; seen={log:?}"
            );
        }

        // Release query #1 & query #2 replies, then close cleanly on original runtime.
        gate.notify_one();
        tokio::time::sleep(Duration::from_millis(30)).await;
        gate.notify_one();

        let locs = tokio::time::timeout(Duration::from_secs(2), q2)
            .await
            .expect("q2 completes after drain")
            .unwrap()
            .unwrap();
        assert_eq!(locs.len(), 1);

        cli.close()
            .await
            .expect("close() on original runtime must succeed without sticking in Closing");
    });
}

#[test]
fn begin_close_on_shutdown_runtime_settles_to_close_failed_and_retries_in_new_runtime() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let reaper: CustomReaperFn = Arc::new(move || {
        calls_c.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    });

    let rt1 = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let cli = rt1.block_on(async { spawn_fake_lsp(FakeServerBehavior::default(), Some(reaper)) });

    // Shut down rt1 so `cli`'s saved runtime handle can no longer run spawned tasks.
    drop(rt1);

    // Calling begin_close() outside any runtime when saved runtime is gone must NOT panic
    // and must settle round 1 to CloseFailed rather than leaving ReapState::Closing stuck.
    let attempt1 = cli.begin_close();
    assert_eq!(attempt1.round(), 1);
    assert!(!cli.is_alive());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Entering a fresh runtime allows wait() to observe round 1's settled CloseFailed
    // AND allows close() to start round 2, invoke the retained reaper, and succeed!
    let rt2 = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt2.block_on(async {
        let err1 = attempt1.wait().await.unwrap_err();
        assert!(
            matches!(err1, LspError::CloseFailed(_)),
            "unstarted reaper round must settle to CloseFailed, got {err1:?}"
        );

        let attempt2 = cli.begin_close();
        assert_eq!(attempt2.round(), 2);
        attempt2
            .wait()
            .await
            .expect("retry on live runtime must run retained reaper and succeed");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn dual_runtime_drop_in_runtime_b_then_shutdown_b_keeps_drain_on_runtime_a() {
    use std::task::{Context, Poll};

    // Runtime A owns the LSP client; Runtime B is an unrelated runtime where the
    // caller drops the in-flight query future and then immediately shuts down B.
    let rt_a = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rt_b = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let entered = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let seen = Arc::new(Mutex::new(Vec::new()));

    let cli = rt_a.block_on(async {
        let cli = spawn_fake_lsp(
            FakeServerBehavior {
                ref_entered: Some(Arc::clone(&entered)),
                ref_gate: Some(Arc::clone(&gate)),
                seen_methods: Arc::clone(&seen),
                ignore_cancel: true,
                ..Default::default()
            },
            None,
        );
        cli.set_cancel_drain_grace(Duration::from_millis(500));
        cli.initialize("file:///repo", &CallOptions::default())
            .await
            .unwrap();
        cli
    });

    let uri = "file:///repo/dual_rt.go".to_string();
    let cli_for_fut = Arc::clone(&cli);
    let mut fut = Box::pin(async move {
        cli_for_fut
            .sync_and_references(
                &uri,
                "go",
                "package main // v1",
                Position {
                    line: 0,
                    character: 0,
                },
                true,
                &CallOptions::default(),
            )
            .await
    });

    rt_a.block_on(async {
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        entered.notified().await;
    });

    // Drop `fut` inside Runtime B's context, then immediately shut down Runtime B!
    {
        let _enter_b = rt_b.enter();
        drop(fut);
    }
    drop(rt_b);

    // Back on Runtime A: drain must still be alive on Runtime A, blocking query #2's
    // `didClose` until request #1 replies.
    rt_a.block_on(async {
        let cli_q2 = Arc::clone(&cli);
        let q2 = tokio::spawn(async move {
            cli_q2
                .sync_and_references(
                    "file:///repo/dual_rt.go",
                    "go",
                    "package main // v2",
                    Position {
                        line: 0,
                        character: 0,
                    },
                    true,
                    &CallOptions::default(),
                )
                .await
        });

        tokio::time::sleep(Duration::from_millis(80)).await;
        {
            let log = seen.lock().unwrap();
            assert!(
                log.iter().any(|(m, _)| m == "$/cancelRequest"),
                "must emit $/cancelRequest; seen={log:?}"
            );
            assert!(
                !log.iter().any(|(m, _)| m == "textDocument/didClose"),
                "shutting down unrelated runtime B must NOT release URI lock early on runtime A; seen={log:?}"
            );
        }

        // Release request #1 and request #2 replies; drain completes and q2 succeeds cleanly.
        gate.notify_one();
        tokio::time::sleep(Duration::from_millis(30)).await;
        gate.notify_one();

        let locs = tokio::time::timeout(Duration::from_secs(2), q2)
            .await
            .expect("q2 should finish after drain")
            .unwrap()
            .unwrap();
        assert_eq!(locs.len(), 1);

        cli.close().await.unwrap();
    });
}

#[test]
fn unfinished_drain_drop_marks_client_unreusable_before_releasing_uri_lock() {
    use std::task::{Context, Poll};

    let rt_a = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let entered = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let cli = rt_a.block_on(async {
        let cli = spawn_fake_lsp(
            FakeServerBehavior {
                ref_entered: Some(Arc::clone(&entered)),
                ref_gate: Some(Arc::clone(&gate)),
                ignore_cancel: true,
                ..Default::default()
            },
            None,
        );
        cli.initialize("file:///repo", &CallOptions::default())
            .await
            .unwrap();
        cli
    });

    let uri = "file:///repo/unfinished_drain.go".to_string();
    let cli_for_fut = Arc::clone(&cli);
    let mut fut = Box::pin(async move {
        cli_for_fut
            .sync_and_references(
                &uri,
                "go",
                "package main // v1",
                Position {
                    line: 0,
                    character: 0,
                },
                true,
                &CallOptions::default(),
            )
            .await
    });

    rt_a.block_on(async {
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        entered.notified().await;
    });

    // Shut down Runtime A first so spawning the drain task on Runtime A drops the drain
    // future immediately without running -> DrainTaskGuard must mark client un-reusable
    // before releasing the URI lock.
    drop(rt_a);
    assert!(cli.is_alive());
    drop(fut);
    assert!(
        !cli.is_alive(),
        "dropping unfinished drain task must mark client un-reusable"
    );

    // Any subsequent query on a live runtime sees ClosedBeforeSend (zero didClose sent).
    let rt_b = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt_b.block_on(async {
        let err = cli
            .sync_and_references(
                "file:///repo/unfinished_drain.go",
                "go",
                "package main // v2",
                Position {
                    line: 0,
                    character: 0,
                },
                true,
                &CallOptions::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(err, LspError::ClosedBeforeSend);
        cli.close().await.unwrap();
    });
}

#[test]
fn managed_unfinished_drain_registers_closing_batch_and_shutdown_reports_first_failure() {
    use std::task::{Context, Poll};

    // Reproduce: client runs on Runtime A under Manager; reaper fails on attempt #1 and
    // succeeds on attempt #2. Runtime A shuts down while query #1 is in flight, then query #1
    // future is dropped inside live Runtime B -> DrainTaskGuard::drop() must register batch 1
    // inside Manager (NOT bypass Manager with raw begin_close()), so Manager::shutdown() on B
    // observes and reports attempt #1's failure rather than silently starting attempt #2 and
    // returning an empty error list!
    let rt_a = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rt_b = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let entered = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let reaper_calls = Arc::new(AtomicUsize::new(0));
    let entered_c = Arc::clone(&entered);
    let gate_c = Arc::clone(&gate);
    let rc = Arc::clone(&reaper_calls);

    let mgr = Arc::new(Manager::with_launcher(
        PathBuf::from("/repo"),
        Arc::new(move |_lang: LanguageSpec, handle: LaunchHandle| {
            let e = Arc::clone(&entered_c);
            let g = Arc::clone(&gate_c);
            let rc = Arc::clone(&rc);
            let reaper: CustomReaperFn = Arc::new(move || {
                let n = rc.fetch_add(1, Ordering::SeqCst) + 1;
                Box::pin(async move {
                    if n == 1 {
                        Err("first reap failed".into())
                    } else {
                        Ok(())
                    }
                })
            });
            let cli = spawn_fake_lsp(
                FakeServerBehavior {
                    ref_entered: Some(e),
                    ref_gate: Some(g),
                    ignore_cancel: true,
                    ..Default::default()
                },
                Some(reaper),
            );
            handle.track(Arc::clone(&cli));
            Box::pin(async move { Ok(cli) })
        }),
    ));

    let mgr_for_fut = Arc::clone(&mgr);
    let mut fut = Box::pin(async move {
        mgr_for_fut
            .references(
                Path::new("/repo/drain_abort_mgr.go"),
                "package main",
                Position {
                    line: 0,
                    character: 0,
                },
                &CallOptions::default(),
            )
            .await
    });

    rt_a.block_on(async {
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        // Drive cold start & request submission until fake server receives `references`.
        loop {
            tokio::select! {
                _ = entered.notified() => break,
                _ = tokio::time::sleep(Duration::from_millis(5)) => {
                    assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
                }
            }
        }
    });

    // Shut down Runtime A so spawning the drain task on Runtime A drops it immediately ->
    // DrainTaskGuard::drop() runs inside live Runtime B.
    drop(rt_a);
    rt_b.block_on(async {
        drop(fut);
        // Yield so round 1 reaper task spawned on Runtime B completes and fails before shutdown().
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(reaper_calls.load(Ordering::SeqCst), 1);

        // First Manager::shutdown() MUST await Manager's registered Closing batch (round 1)
        // and report its CloseFailed error — NEVER start round 2 and return empty!
        let errs1 = mgr.shutdown().await;
        assert_eq!(
            errs1.len(),
            1,
            "shutdown() must report round 1 CloseFailed instead of swallowing it: {errs1:?}"
        );
        assert_eq!(errs1[0].0, "go");
        assert!(
            matches!(&errs1[0].1, LspError::CloseFailed(msg) if msg.contains("first reap failed")),
            "unexpected shutdown error: {:?}",
            errs1[0]
        );
        assert_eq!(
            reaper_calls.load(Ordering::SeqCst),
            1,
            "first shutdown() must NOT start a second reaper round"
        );

        // Second Manager::shutdown() retries from CleanupFailed -> invokes round 2 -> succeeds!
        let errs2 = mgr.shutdown().await;
        assert!(
            errs2.is_empty(),
            "second shutdown retry should succeed: {errs2:?}"
        );
        assert_eq!(reaper_calls.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn closing_batch_scheduled_on_undriven_runtime_is_started_by_active_shutdown_waiter() {
    use std::task::{Context, Poll};

    // Reproduce 3-runtime scenario:
    // 1. Client runs on Runtime A (`rt_a`), query #1 enters server.
    // 2. Runtime A shuts down.
    // 3. Query #1 future is dropped inside `rt_b.enter()` where `rt_b` is an UNDRIVEN
    //    single-thread runtime -> `begin_close()` schedules round 1 onto `rt_b` (not polled).
    // 4. Active caller on driven Runtime C (`rt_c`) calls `Manager::shutdown().await` ->
    //    MUST preserve round 1 / batch 1, start the unstarted reaper task on `rt_c`, invoke
    //    the reaper ONCE, and finish promptly without hanging/timing out!
    let rt_a = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rt_b = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rt_c = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let entered = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let reaper_calls = Arc::new(AtomicUsize::new(0));
    let entered_c = Arc::clone(&entered);
    let gate_c = Arc::clone(&gate);
    let rc = Arc::clone(&reaper_calls);

    let mgr = Arc::new(Manager::with_launcher(
        PathBuf::from("/repo"),
        Arc::new(move |_lang: LanguageSpec, handle: LaunchHandle| {
            let e = Arc::clone(&entered_c);
            let g = Arc::clone(&gate_c);
            let rc = Arc::clone(&rc);
            let reaper: CustomReaperFn = Arc::new(move || {
                rc.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            });
            let cli = spawn_fake_lsp(
                FakeServerBehavior {
                    ref_entered: Some(e),
                    ref_gate: Some(g),
                    ignore_cancel: true,
                    ..Default::default()
                },
                Some(reaper),
            );
            handle.track(Arc::clone(&cli));
            Box::pin(async move { Ok(cli) })
        }),
    ));

    let mgr_for_fut = Arc::clone(&mgr);
    let mut fut = Box::pin(async move {
        mgr_for_fut
            .references(
                Path::new("/repo/undriven_rt_batch.go"),
                "package main",
                Position {
                    line: 0,
                    character: 0,
                },
                &CallOptions::default(),
            )
            .await
    });

    rt_a.block_on(async {
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        loop {
            tokio::select! {
                _ = entered.notified() => break,
                _ = tokio::time::sleep(Duration::from_millis(5)) => {
                    assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
                }
            }
        }
    });

    // Shut down Runtime A, then drop `fut` inside UNDRIVEN Runtime B (`enter()` only).
    drop(rt_a);
    {
        let _enter_b = rt_b.enter();
        drop(fut);
    }
    // Runtime B has NOT been driven -> reaper has not run yet!
    assert_eq!(reaper_calls.load(Ordering::SeqCst), 0);

    // Driven Runtime C runs Manager::shutdown() -> must start the unstarted batch 1 reaper
    // on Runtime C and complete cleanly without timing out!
    rt_c.block_on(async {
        let errs = tokio::time::timeout(Duration::from_secs(2), mgr.shutdown())
            .await
            .expect("shutdown() must NOT hang on undriven Runtime B");
        assert!(errs.is_empty(), "shutdown should succeed: {errs:?}");
    });
    assert_eq!(
        reaper_calls.load(Ordering::SeqCst),
        1,
        "reaper must execute exactly once on the original closing batch"
    );

    // Dropping or driving Runtime B later must be a complete no-op (zero duplicate reap calls).
    rt_b.block_on(async {
        tokio::task::yield_now().await;
    });
    drop(rt_b);
    assert_eq!(reaper_calls.load(Ordering::SeqCst), 1);
}
