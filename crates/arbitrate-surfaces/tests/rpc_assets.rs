#[path = "rpc_assets/groups.rs"]
mod groups;

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use arbitrate_core::paths::Paths;
use arbitrate_state::{
    atomic::random_bytes_8,
    session::{Session, Store},
};
use arbitrate_surfaces::rpc::{Registry, Response, dispatch_asset, methods::register_all_with};
use serde_json::{Value, json};

const SID: &str = "20260121-103045-0123456789abcdef";
const CHILD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

struct Fixture {
    root: PathBuf,
    paths: Paths,
    store: Store,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "arbitrate-rpc-assets-{}-{:016x}",
            std::process::id(),
            u64::from_ne_bytes(random_bytes_8().unwrap())
        ));
        let paths = Paths::from_root(root.clone());
        let store = Store::at(paths.sessions()).unwrap();
        store.ensure_dir().unwrap();
        Self { root, paths, store }
    }

    fn registry(&self) -> Registry {
        let mut registry = Registry::new();
        register_all_with(
            &mut registry,
            Paths::from_root(self.paths.root()),
            self.store.clone(),
        );
        registry
    }

    fn write_session(&self, messages: &[Value]) -> PathBuf {
        let mut session = Session::new_at("deepseek-chat", "/work", "", false, false, 0).unwrap();
        session.id = SID.into();
        session.committed_message_count = messages.len();
        let path = self.store.dir().join(format!("{SID}.jsonl"));
        let mut file = fs::File::create(&path).unwrap();
        writeln!(
            file,
            "{}",
            serde_json::to_string(&session.to_header()).unwrap()
        )
        .unwrap();
        for message in messages {
            writeln!(file, "{message}").unwrap();
        }
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn call(reg: &Registry, method: &str, params: Value) -> Response {
    dispatch_asset(
        reg,
        &serde_json::to_vec(&json!({
            "jsonrpc":"2.0", "id":1, "method":method, "params":params
        }))
        .unwrap(),
    )
    .await
    .unwrap()
}

fn result(response: Response) -> Value {
    assert!(response.error.is_none(), "{:?}", response.error);
    serde_json::from_str(response.result.unwrap().get()).unwrap()
}

fn snapshot(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>, fs::Permissions)> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            entries.push((
                path.clone(),
                None,
                fs::metadata(&path).unwrap().permissions(),
            ));
            entries.extend(snapshot(&path));
        } else {
            entries.push((
                path.clone(),
                Some(fs::read(&path).unwrap()),
                fs::metadata(&path).unwrap().permissions(),
            ));
        }
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    entries
}

#[tokio::test]
async fn envelope_keeps_raw_ids_and_falsy_results_and_skips_notifications() {
    let mut reg = Registry::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    reg.register(
        "echo",
        Arc::new(move |p| {
            counter.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                Ok(p.map_or(Value::Null, |raw| serde_json::from_str(raw.get()).unwrap()))
            })
        }),
    );
    let notify = br#"{"jsonrpc":"2.0","method":"echo","params":true}"#;
    assert!(dispatch_asset(&reg, notify).await.is_none());
    let ids = [
        "null",
        r#""\u0078""#,
        "1234567890123456789012345678901234567890",
    ];
    for value in ["null", "false", "0", r#""""#] {
        for id in ids {
            let body = format!(r#"{{"jsonrpc":"2.0","method":"echo","params":{value},"id":{id}}}"#);
            let response = dispatch_asset(&reg, body.as_bytes()).await.unwrap();
            assert_eq!(response.id.get(), id);
            assert_eq!(response.result.unwrap().get(), value);
            assert!(response.error.is_none());
        }
    }
    assert_eq!(calls.load(Ordering::Relaxed), 12);
}

#[tokio::test]
async fn envelope_separates_parse_validation_and_dispatch_errors() {
    let reg = Registry::new();
    for (body, id, code) in [
        (r#"{"id":"kept"} trailing"#, "null", -32700),
        (r#"["2.0",1,"session/list",null]"#, "null", -32600),
        (r#"false"#, "null", -32600),
        (
            r#"{"jsonrpc":2,"id":"\u0078","method":"x"}"#,
            r#""\u0078""#,
            -32600,
        ),
        (r#"{"jsonrpc":"2.0","method":""}"#, "null", -32600),
        (
            r#"{"jsonrpc":"2.0","id":0,"method":"agent/prompt"}"#,
            "0",
            -32601,
        ),
    ] {
        let response = dispatch_asset(&reg, body.as_bytes()).await.unwrap();
        assert_eq!(response.id.get(), id, "{body}");
        assert_eq!(response.error.unwrap().code, code, "{body}");
        assert!(response.result.is_none());
    }
}

#[tokio::test]
async fn session_list_titles_and_headers_are_read_only() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    assert_eq!(
        result(call(&registry, "session/list", json!(true)).await),
        json!({"sessions":[]})
    );
    let mut messages = vec![json!({"role":"assistant","content":""}); 31];
    messages.push(json!({"role":"user","content":format!("  {}  \nnext", "汉".repeat(81))}));
    fixture.write_session(&messages);
    fs::write(
        fixture
            .store
            .dir()
            .join("20260121-103046-0123456789abcdef.jsonl"),
        "broken",
    )
    .unwrap();
    let before = snapshot(&fixture.root);
    assert_eq!(
        result(call(&registry, "session/list", json!([true])).await),
        json!({"sessions":[{"sid":SID,"title":format!("{}…", "汉".repeat(80)),
            "started_at":"1970-01-01T00:00:00Z","last_at":"1970-01-01T00:00:00Z",
            "turns":0,"tool_calls":0,"model":"deepseek-chat","cwd":"/work"}]})
    );
    let obj = result(call(&registry, "session/get", json!({"sid":SID})).await);
    assert_eq!(obj["header"]["id"], SID);
    assert_eq!(obj["header"]["created_at"], "1970-01-01T00:00:00Z");
    assert_eq!(obj["turns"], 0);
    assert_eq!(obj["cumulative_usage"], obj["header"]["usage"]);
    assert!(obj["header"].get("messages").is_none());
    assert_eq!(snapshot(&fixture.root), before);
    messages.insert(0, json!({"role":"assistant","content":""}));
    fixture.write_session(&messages);
    assert_eq!(
        result(call(&registry, "session/list", Value::Null).await)["sessions"][0]["title"],
        ""
    );
}

#[tokio::test]
async fn message_pages_preserve_extensions_and_project_calls() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    let first = json!({"role":"user","content":"first"});
    let assistant = json!({"role":"assistant","content":"","reasoning_content":"reasoning",
        "predicted_next":"next","images":[{"asset":"img/example.png"}],
        "tool_calls":[{"id":"x","kind":"function","name":"read","arguments":"{}"}],
        "extra":{"flag":true}});
    let path = fixture.write_session(&[first.clone(), assistant.clone()]);
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(
        file,
        "{}",
        json!({"role":"tool","tool_call_id":"x","name":"read","content":"third"})
    )
    .unwrap();
    write!(file, "{{\"role\":").unwrap();
    let page = result(
        call(
            &registry,
            "session/messages",
            json!({"sid":SID,"cursor":null,"limit":1}),
        )
        .await,
    );
    assert_eq!(page, json!({"messages":[first],"next_cursor":"1"}));
    let page = result(
        call(
            &registry,
            "session/messages",
            json!({"sid":SID,"cursor":"1","limit":2}),
        )
        .await,
    );
    let mut projected = assistant;
    projected["tool_calls"] =
        json!([{"id":"x","type":"function","function":{"name":"read","arguments":"{}"}}]);
    assert_eq!(
        page,
        json!({"messages":[projected,{"role":"tool","tool_call_id":"x","name":"read","content":"third"}]})
    );
    assert_eq!(
        result(
            call(
                &registry,
                "session/messages",
                json!({"sid":SID,"cursor":"500","limit":500})
            )
            .await
        ),
        json!({"messages":[]})
    );
    assert_eq!(
        result(
            call(
                &registry,
                "session/messages",
                json!({"sid":SID,"limit":null})
            )
            .await
        )["messages"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn message_pages_walk_during_synchronized_append() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    let mut expected = vec![json!({"role":"user","content":"initial"})];
    let path = fixture.write_session(&expected);
    let (ready_tx, mut ready_rx) = tokio::sync::mpsc::channel(1);
    let (resume_tx, mut resume_rx) = tokio::sync::mpsc::channel(1);
    let writer = tokio::spawn(async move {
        let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
        for index in 0..12 {
            let line = json!({"role":"user","content":format!("append {index}")}).to_string();
            let half = line.len() / 2;
            file.write_all(&line.as_bytes()[..half]).unwrap();
            ready_tx.send(index).await.unwrap();
            if resume_rx.recv().await.is_none() {
                return;
            }
            file.write_all(&line.as_bytes()[half..]).unwrap();
            file.write_all(b"\n").unwrap();
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while let Some(index) = ready_rx.recv().await {
            let mut cursor = Value::Null;
            let mut actual = Vec::new();
            loop {
                let page = result(
                    call(
                        &registry,
                        "session/messages",
                        json!({"sid":SID,"cursor":cursor,"limit":2}),
                    )
                    .await,
                );
                actual.extend(page["messages"].as_array().unwrap().iter().cloned());
                let Some(next) = page.get("next_cursor") else {
                    break;
                };
                cursor = next.clone();
            }
            assert_eq!(actual, expected, "partial append {index}");
            expected.push(json!({"role":"user","content":format!("append {index}")}));
            resume_tx.send(()).await.unwrap();
        }
        writer.await.unwrap();
        let page = result(
            call(
                &registry,
                "session/messages",
                json!({"sid":SID,"limit":500}),
            )
            .await,
        );
        assert_eq!(page["messages"], json!(expected));
    })
    .await
    .expect("concurrent pagination timed out");
}

#[tokio::test]
async fn asset_methods_report_invalid_params_missing_resources_and_lost_roots() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    for params in [
        json!([SID]),
        json!({"sid":null}),
        json!({"sid":""}),
        json!({"sid":"x.y"}),
        json!({"sid":"../x"}),
        json!({"sid":"x\\y"}),
    ] {
        for method in ["session/get", "session/messages"] {
            assert_eq!(
                call(&registry, method, params.clone())
                    .await
                    .error
                    .unwrap()
                    .code,
                -32602
            );
        }
    }
    for params in [
        json!({"sid":SID,"limit":0}),
        json!({"sid":SID,"limit":501}),
        json!({"sid":SID,"cursor":"-1"}),
        json!({"sid":SID,"cursor":"9223372036854775808"}),
        json!({"sid":SID,"cursor":"999999999999999999999999"}),
        json!({"sid":SID,"cursor":"a"}),
    ] {
        assert_eq!(
            call(&registry, "session/messages", params)
                .await
                .error
                .unwrap()
                .code,
            -32602
        );
    }
    for method in [
        "session/get",
        "session/messages",
        "stats/cache",
        "stats/friction",
    ] {
        let error = call(&registry, method, json!({"sid":"short"}))
            .await
            .error
            .unwrap();
        assert_eq!(error.code, -32001);
        assert_eq!(error.data, Some(json!({"sid":"short"})));
    }
    for method in ["stats/cache", "stats/friction"] {
        let error = call(&registry, method, Value::Null).await.error.unwrap();
        assert_eq!(error.code, -32001);
        assert_eq!(error.data, Some(json!({"sid":""})));
    }
    fs::remove_dir(fixture.store.dir()).unwrap();
    for method in ["session/list", "stats/cache", "project/list"] {
        for _ in 0..2 {
            assert_eq!(
                call(&registry, method, Value::Null)
                    .await
                    .error
                    .unwrap()
                    .code,
                -32603
            );
        }
    }
}

#[tokio::test]
async fn stats_uses_headers_for_cache_and_folds_only_session_messages_for_friction() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    let error = arbitrate_agent::TOOL_ERROR_PREFIX;
    let deny = arbitrate_tools::permission::ERR_DENIED_PREFIX;
    let path = fixture.write_session(&[
        json!({"role":"assistant","tool_calls":[
            {"id":"x","name":"read","arguments":"{\"a\":1,\"b\":2}"},
            {"id":"y","name":"read","arguments":"{\"b\":2,\"a\":1}"},
            {"id":"z","name":"other","arguments":"{}"}
        ]}),
        json!({"role":"tool","tool_call_id":"x","content":format!("{error}{deny} denied")}),
        json!({"role":"tool","tool_call_id":"y","content":format!("{error} failed")}),
        json!({"role":"tool","tool_call_id":"z","content":"ok"}),
        json!({"role":"assistant","content":"done"}),
    ]);
    let before = snapshot(&fixture.root);
    assert_eq!(
        result(call(&registry, "stats/friction", json!({"sid":""})).await),
        json!({"sid":SID,"summary":{"turns":2,"tool_calls":3,"tools":{
            "read":{"calls":2,"errors":2,"denied":1,"repeats":1},
            "other":{"calls":1,"errors":0,"denied":0,"repeats":0}
        }}})
    );
    assert_eq!(snapshot(&fixture.root), before);
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(b"broken\n")
        .unwrap();
    assert_eq!(
        result(call(&registry, "stats/cache", json!({"sid":null})).await),
        json!({"sid":SID,"model":"deepseek-chat","usage":{"prompt_tokens":0,
            "completion_tokens":0,"total_tokens":0,"prompt_cache_hit_tokens":0,
            "prompt_cache_miss_tokens":0},"hit_ratio":0.0,"cost_usd":0.0})
    );
    assert_eq!(
        call(&registry, "stats/friction", json!({"sid":SID}))
            .await
            .error
            .unwrap()
            .code,
        -32603
    );
    fixture.write_session(&[]);
    assert_eq!(
        result(call(&registry, "stats/friction", json!({"sid":SID})).await),
        json!({"sid":SID,"summary":{"turns":0,"tool_calls":0,"tools":{}}})
    );
}

#[tokio::test]
async fn registers_exactly_twelve_asset_methods() {
    let fixture = Fixture::new();
    let reg = fixture.registry();
    assert_eq!(reg.len(), 12);
    for method in [
        "session/list",
        "session/get",
        "session/messages",
        "memory/projects",
        "memory/list",
        "memory/get",
        "project/list",
        "project/get",
        "hooks/list",
        "hooks/audit/tail",
        "stats/cache",
        "stats/friction",
    ] {
        let response = call(&reg, method, Value::Null).await;
        assert!(response.error.is_none_or(|e| e.code != -32601), "{method}");
    }
}

#[tokio::test]
async fn default_families_resolve_lazily_and_cache_only_initial_failures() {
    const CHILD: &str = "ARBITRATE_TEST_RPC_DEFAULT_CHILD";
    if let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) {
        use arbitrate_surfaces::rpc::methods::register_all;
        let mut registry = Registry::new();
        register_all(&mut registry);
        let blocked = root.join("blocked");
        let sessions = blocked.join("sessions");
        let paths = Paths::from_root(root.join("home"));
        assert!(!paths.root().exists());
        assert!(!blocked.exists());
        fs::write(&blocked, "not a directory").unwrap();
        assert_eq!(
            call(&registry, "session/list", Value::Null)
                .await
                .error
                .unwrap()
                .code,
            -32603
        );
        assert_eq!(
            result(call(&registry, "memory/projects", Value::Null).await),
            json!({"projects":[]})
        );
        fs::remove_file(&blocked).unwrap();
        assert_eq!(
            call(&registry, "session/list", Value::Null)
                .await
                .error
                .unwrap()
                .code,
            -32603
        );
        let error = call(&registry, "stats/cache", Value::Null)
            .await
            .error
            .unwrap();
        assert_eq!(error.code, -32001);
        assert!(!blocked.exists());
        assert!(!paths.root().exists());

        let mut created = Session::new_at("deepseek-flash", "", "", false, false, 0).unwrap();
        created.id = SID.into();
        let store = Store::at(&sessions).unwrap();
        drop(store.create(created).unwrap());
        let before = snapshot(&root);
        assert_eq!(
            result(call(&registry, "stats/cache", Value::Null).await)["sid"],
            SID
        );
        assert_eq!(snapshot(&root), before);
        fs::rename(&sessions, blocked.join("moved")).unwrap();
        assert_eq!(
            call(&registry, "stats/cache", Value::Null)
                .await
                .error
                .unwrap()
                .code,
            -32603
        );
        fs::rename(blocked.join("moved"), &sessions).unwrap();
        assert_eq!(
            result(call(&registry, "stats/cache", Value::Null).await)["sid"],
            SID
        );
        return;
    }
    let fixture = Fixture::new();
    let output = tokio::process::Command::new(std::env::current_exe().unwrap())
        .kill_on_drop(true)
        .arg("--exact")
        .arg("default_families_resolve_lazily_and_cache_only_initial_failures")
        .env(CHILD, &fixture.root)
        .env("SEEK_HOME", fixture.root.join("home"))
        .env("SEEK_SESSIONS_DIR", fixture.root.join("blocked/sessions"))
        .output();
    let output = tokio::time::timeout(CHILD_TIMEOUT, output)
        .await
        .expect("default RPC fixture timed out")
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn default_sessions_ignore_legacy_root_and_honor_explicit_override() {
    const CHILD: &str = "ARBITRATE_TEST_RPC_ROOT_CHILD";
    if let Some(mode) = std::env::var_os(CHILD) {
        let root = PathBuf::from(std::env::var_os("HOME").unwrap());
        let legacy = root.join(".seek");
        let before = snapshot(&legacy);
        let mut registry = Registry::new();
        arbitrate_surfaces::rpc::methods::register_all(&mut registry);
        let sessions = result(call(&registry, "session/list", Value::Null).await);
        if mode == "default" {
            assert_eq!(sessions, json!({"sessions":[]}));
            assert!(!root.join(".arbitrate").exists());
        } else {
            assert_eq!(sessions["sessions"].as_array().unwrap().len(), 1);
            assert_eq!(sessions["sessions"][0]["model"], "explicit");
        }
        assert_eq!(snapshot(&legacy), before);
        return;
    }
    let fixture = Fixture::new();
    for (dir, model) in [
        (fixture.root.join(".seek/sessions"), "legacy-decoy"),
        (fixture.root.join("explicit"), "explicit"),
    ] {
        let store = Store::at(dir).unwrap();
        let mut session = Session::new_at(model, "", "", false, false, 0).unwrap();
        session.id = SID.into();
        drop(store.create(session).unwrap());
    }
    for mode in ["default", "override"] {
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command
            .kill_on_drop(true)
            .arg("--exact")
            .arg("default_sessions_ignore_legacy_root_and_honor_explicit_override")
            .env(CHILD, mode)
            .env("HOME", &fixture.root)
            .env("USERPROFILE", &fixture.root)
            .env_remove("SEEK_HOME")
            .env_remove("SEEK_SESSIONS_DIR");
        if mode == "override" {
            command.env("SEEK_SESSIONS_DIR", fixture.root.join("explicit"));
        }
        let output = tokio::time::timeout(CHILD_TIMEOUT, command.output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[tokio::test]
async fn simultaneous_asset_calls_keep_their_own_params_and_ids() {
    let mut registry = Registry::new();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    registry.register(
        "echo",
        Arc::new(move |params| {
            let barrier = Arc::clone(&barrier);
            Box::pin(async move {
                barrier.wait().await;
                Ok(serde_json::from_str(params.unwrap().get()).unwrap())
            })
        }),
    );
    let (left, right) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(
            dispatch_asset(
                &registry,
                br#"{"jsonrpc":"2.0","id":"left","method":"echo","params":{"side":0}}"#
            ),
            dispatch_asset(
                &registry,
                br#"{"jsonrpc":"2.0","id":"right","method":"echo","params":{"side":1}}"#
            ),
        )
    })
    .await
    .unwrap();
    for (response, id, side) in [(left, r#""left""#, 0), (right, r#""right""#, 1)] {
        let response = response.unwrap();
        assert_eq!(response.id.get(), id);
        assert_eq!(result(response), json!({"side":side}));
    }
}

#[tokio::test]
async fn unreadable_or_out_of_range_session_fields_fail_only_their_projection() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    let path = fixture.write_session(&[json!({"role":"user","content":"title"})]);
    let header = fs::read_to_string(&path).unwrap();
    let mut first: Value = serde_json::from_str(header.lines().next().unwrap()).unwrap();
    fs::write(&path, format!("{first}\nbroken\n")).unwrap();
    assert_eq!(
        result(call(&registry, "session/list", Value::Null).await)["sessions"][0]["title"],
        ""
    );
    assert_eq!(
        call(&registry, "session/messages", json!({"sid":SID}))
            .await
            .error
            .unwrap()
            .code,
        -32603
    );
    assert_eq!(
        result(call(&registry, "session/get", json!({"sid":SID})).await)["header"]["id"],
        SID
    );
    first["updated_at"] = json!(253_402_300_800i64);
    fs::write(&path, format!("{first}\n")).unwrap();
    assert_eq!(
        call(&registry, "session/list", Value::Null)
            .await
            .error
            .unwrap()
            .code,
        -32603
    );
    assert_eq!(
        call(&registry, "session/get", json!({"sid":SID}))
            .await
            .error
            .unwrap()
            .code,
        -32603
    );
}

#[tokio::test]
async fn pagination_walk_keeps_order_while_an_append_becomes_visible() {
    let fixture = Fixture::new();
    let registry = fixture.registry();
    let mut messages: Vec<_> = (0..54)
        .map(|n| json!({"role":"user","content": n.to_string()}))
        .collect();
    let path = fixture.write_session(&messages);
    let first = result(call(&registry, "session/messages", json!({"sid":SID})).await);
    assert_eq!(first["messages"], json!(&messages[..50]));
    assert_eq!(first["next_cursor"], "50");

    let appended = json!({"role":"assistant","content":"new"});
    let truncated = format!("{appended}");
    let split = truncated.len() - 1;
    let mut writer = fs::OpenOptions::new().append(true).open(path).unwrap();
    writer.write_all(&truncated.as_bytes()[..split]).unwrap();
    let during = result(
        call(
            &registry,
            "session/messages",
            json!({"sid":SID,"cursor":"50","limit":5}),
        )
        .await,
    );
    assert_eq!(during, json!({"messages": &messages[50..]}));
    writeln!(writer, "}}").unwrap();
    messages.push(appended);
    let after = result(
        call(
            &registry,
            "session/messages",
            json!({"sid":SID,"cursor":"50","limit":5}),
        )
        .await,
    );
    assert_eq!(after, json!({"messages": &messages[50..]}));
    let mut walked = Vec::new();
    let mut cursor = Value::Null;
    loop {
        let page = result(
            call(
                &registry,
                "session/messages",
                json!({"sid":SID,"cursor":cursor,"limit":5}),
            )
            .await,
        );
        walked.extend(page["messages"].as_array().unwrap().iter().cloned());
        match page.get("next_cursor") {
            Some(next) => {
                assert_eq!(next, &json!(walked.len().to_string()));
                assert!(walked.len() < messages.len());
                cursor = next.clone();
            }
            None => break,
        }
    }
    assert_eq!(walked, messages);
}
