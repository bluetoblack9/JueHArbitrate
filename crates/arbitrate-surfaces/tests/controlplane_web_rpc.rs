mod web_support;
use arbitrate_core::paths::Paths;
use arbitrate_state::{
    memory::{Entry, ProjectMemory},
    session::{Session, Store},
};
use arbitrate_surfaces::rpc::{RpcError, methods::register_all_with};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use web_support::*;

async fn call(s: &Server, method: &str, params: Value) -> Value {
    let data = json!({"jsonrpc":"2.0","method":method,"id":"tab-1","params":params});
    let r = request(
        s.addr,
        "POST",
        "/rpc?conv=bad:ignored",
        &[("Cookie", &format!("seek_web_token={TOKEN}"))],
        data.to_string().as_bytes(),
    )
    .await;
    assert_eq!(r.status, 200);
    let body = r.json();
    assert_eq!(body["id"], "tab-1");
    body
}
#[tokio::test]
async fn rpc_transport_keeps_notifications_distinct_from_null_ids() {
    let dir = TempDir::new("rpc");
    let paths = Paths::from_root(dir.path());
    let mut web = frontend(&paths);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let reg = web.rpc_registry_mut().unwrap();
    reg.register(
        "test",
        Arc::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(Value::Null) })
        }),
    );
    reg.register(
        "fail",
        Arc::new(|_| Box::pin(async { Err(RpcError::new(-32603, "fixture")) })),
    );
    let s = launch(web).await;
    let h = [("Authorization", BEARER)];
    assert_eq!(request(s.addr, "GET", "/rpc", &[], b"").await.status, 401);
    assert_eq!(request(s.addr, "GET", "/rpc", &h, b"").await.status, 405);
    assert_eq!(
        call(&s, "session/list", json!({})).await["error"]["code"],
        -32601
    );
    assert_eq!(call(&s, "fail", json!({})).await["error"]["code"], -32603);
    let n = request(
        s.addr,
        "POST",
        "/rpc",
        &h,
        br#"{"jsonrpc":"2.0","method":"test"}"#,
    )
    .await;
    assert_eq!(n.status, 204);
    assert!(n.body.is_empty());
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let out = request(
        s.addr,
        "POST",
        "/rpc",
        &h,
        br#"{"jsonrpc":"2.0","id":null,"method":"test"}"#,
    )
    .await;
    assert_eq!(out.json(), json!({"jsonrpc":"2.0","id":null,"result":null}));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    for (bytes, code, id) in [
        ("not json", -32700, Value::Null),
        ("[]", -32600, Value::Null),
        (
            r#"{"jsonrpc":"1.0","method":"test","id":21}"#,
            -32600,
            json!(21),
        ),
    ] {
        let out = request(s.addr, "POST", "/rpc", &h, bytes.as_bytes()).await;
        assert_eq!(out.status, 200);
        assert_eq!(out.json()["error"]["code"], code);
        assert_eq!(out.json()["id"], id);
    }
    let mut large = br#"{"jsonrpc":"2.0","id":1,"method":"test"}"#.to_vec();
    large.resize(1 << 20, b' ');
    assert_eq!(
        request(s.addr, "POST", "/rpc", &h, &large).await.json()["id"],
        1
    );
    let mut chunked = b"100000\r\n".to_vec();
    chunked.extend(large);
    chunked.extend(b"\r\n1\r\nx\r\n0\r\n\r\n");
    let r = request(
        s.addr,
        "POST",
        "/rpc",
        &[h[0], ("Transfer-Encoding", "chunked")],
        &chunked,
    )
    .await;
    assert_eq!(r.status, 413);
    s.stop().await;
}

fn snapshot(
    dir: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    let mut out = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir() {
            out.extend(snapshot(&p));
            out.insert(p, None);
        } else {
            let bytes = std::fs::read(&p).unwrap();
            out.insert(p, Some(bytes));
        }
    }
    out
}

#[tokio::test]
async fn reads_all_twelve_asset_methods_over_http_without_writing() {
    use std::{fs, io::Write};
    let tmp = TempDir::new("assets");
    let paths = Paths::from_root(tmp.path().join(".arbitrate"));
    let store = Store::at(paths.sessions()).unwrap();
    store.ensure_dir().unwrap();
    let cwd = tmp.path().join("project");
    fs::create_dir_all(&cwd).unwrap();
    let memory = ProjectMemory::load_or_create(&paths, &cwd, 1).unwrap();
    memory
        .add(Entry::new("policy", "note", "content"), 2)
        .unwrap();
    let project = json!({"project_id":memory.id()});
    fs::write(
        paths.user_hooks_toml(),
        "[[session_start]]\nname = \"fixture\"\ncommand = \"echo test\"\n",
    )
    .unwrap();
    let mut session = Session::new_at(
        "deepseek-chat",
        cwd.to_str().unwrap(),
        "",
        false,
        false,
        100,
    )
    .unwrap();
    let sid = &session.id;
    let params = json!({"sid":sid});
    let messages = [
        json!({"role":"user","content":"first"}),
        json!({"role":"assistant","tool_calls":[{"id":"x","name":"read","arguments":"{}"},{"id":"y","name":"read","arguments":"{}"}]}),
        json!({"role":"tool","tool_call_id":"x","content":format!("{}{} blocked",arbitrate_agent::TOOL_ERROR_PREFIX,arbitrate_tools::permission::ERR_DENIED_PREFIX)}),
        json!({"role":"tool","tool_call_id":"y","content":"ok"}),
    ];
    session.committed_message_count = messages.len();
    {
        let mut file = fs::File::create(store.dir().join(format!("{sid}.jsonl"))).unwrap();
        writeln!(
            file,
            "{}",
            serde_json::to_string(&session.to_header()).unwrap()
        )
        .unwrap();
        for msg in messages {
            writeln!(file, "{msg}").unwrap();
        }
    }
    let mut web = frontend(&paths);
    register_all_with(web.rpc_registry_mut().unwrap(), paths, store);
    let s = launch(web).await;
    let before = snapshot(tmp.path());
    assert_eq!(
        call(&s, "session/list", json!({})).await["result"]["sessions"][0]["sid"],
        *sid
    );
    assert_eq!(
        call(&s, "session/get", params.clone()).await["result"]["header"]["model"],
        "deepseek-chat"
    );
    let page = call(&s, "session/messages", json!({"sid":sid,"limit":1})).await;
    assert_eq!(
        page["result"],
        json!({"messages":[{"role":"user","content":"first"}],"next_cursor":"1"})
    );
    assert_eq!(
        call(&s, "stats/cache", params.clone()).await["result"]["hit_ratio"],
        0.0
    );
    assert_eq!(
        call(&s, "stats/friction", params).await["result"]["summary"]["tools"]["read"],
        json!({"calls":2,"errors":1,"denied":1,"repeats":1})
    );
    let unknown = "20260121-103045-0123456789abcdef";
    let missing = call(&s, "stats/friction", json!({"sid":unknown})).await;
    assert_eq!(missing["error"]["code"], -32001);
    assert_eq!(missing["error"]["data"]["sid"], unknown);
    assert_eq!(
        call(&s, "session/get", json!({"sid":42})).await["error"]["code"],
        -32602
    );
    for method in ["memory/projects", "project/list"] {
        assert_eq!(
            call(&s, method, json!({})).await["result"]["projects"][0]["project_id"],
            memory.id()
        );
    }
    assert_eq!(
        call(&s, "project/get", project.clone()).await["result"]["sessions"],
        1
    );
    assert_eq!(
        call(&s, "memory/list", project).await["result"]["memories"][0]["name"],
        "policy"
    );
    assert_eq!(
        call(
            &s,
            "memory/get",
            json!({"project_id":memory.id(),"name":"policy"})
        )
        .await["result"]["content"],
        "content"
    );
    assert_eq!(
        call(&s, "hooks/list", json!({})).await["result"]["hooks"][0]["name"],
        "fixture"
    );
    assert_eq!(
        call(&s, "hooks/audit/tail", json!({})).await["result"]["entries"],
        json!([])
    );
    assert_eq!(snapshot(tmp.path()), before);
    s.stop().await;
}
