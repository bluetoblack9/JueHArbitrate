use std::io::{self, Cursor};
use std::path::PathBuf;
use std::time::Duration;

#[path = "../../arbitrate-agent/tests/support/mod.rs"]
mod support;

use arbitrate_agent::session::{SessionBuilder, SessionRuntime, Storage};
use arbitrate_core::paths::Paths;
use arbitrate_state::session::Store;
use arbitrate_surfaces::rpc::StdioServer;
use arbitrate_tools::{
    cancel::{CancelSignal, CancelSource},
    permission::Preference,
};
use serde_json::{Value, json};
use support::Script;
use tokio::io::BufReader;

const INFO: &str = r#"{"jsonrpc":"2.0","method":"agent/info"}"#;

async fn runtime(cancel: &CancelSignal, script: &ScriptFixture) -> SessionRuntime {
    let absent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/rpc-absent");
    let paths = Paths::from_root(absent.join("home"));
    SessionBuilder::new(
        &paths,
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests"),
        script.config(),
        Preference::Ask,
        "date",
    )
    .unwrap()
    .start(Storage::Memory(None), cancel)
    .await
    .unwrap()
}

type ScriptFixture = std::sync::Arc<Script>;

async fn run(input: impl AsRef<[u8]>, script: ScriptFixture) -> (io::Result<()>, Vec<Value>) {
    let (_source, cancel) = CancelSource::new();
    let rt = runtime(&cancel, &script).await;
    let mut output = Vec::new();
    let mut rpc = StdioServer::new(&rt, None, true, false);
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        rpc.serve(Cursor::new(input.as_ref()), &mut output, &cancel),
    )
    .await
    .unwrap();
    let output = std::str::from_utf8(&output).unwrap();
    assert!(output.is_empty() || output.ends_with('\n'));
    (
        result,
        output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
    )
}

#[tokio::test]
async fn info_and_empty_list_use_stdio_envelopes() {
    let (result, rows) = run(
        format!(
            "{INFO}\n\n\r\n{{\"jsonrpc\":\"2.0\",\"id\":-5,\"method\":\"session/list\"}}\r\n{INFO}"
        ),
        Script::new(vec![]),
    )
    .await;
    result.unwrap();
    let info = json!({"jsonrpc":"2.0","result":{"version":"0.9.0","model":"model","yolo":true}});
    assert_eq!(
        rows,
        [
            info.clone(),
            json!({"jsonrpc":"2.0","id":-5,"result":{"sessions":[]}}),
            info
        ]
    );
}

#[tokio::test]
async fn request_codec_keeps_ordered_assignments_and_recovers_after_bad_frames() {
    let input = [
        r#"{"jsonrpc":"2.0","method":"agent/info","id":null}"#,
        r#"{"jsonrpc":"2.0","method":"agent/info","id":0}"#,
        r#"{"jsonrpc":"1","JSONRPC":"2.0","JsonRpc":null,"id":1,"ID":-9223372036854775808,"Id":null,"method":"x","METHOD":"agent/info","Method":null}"#,
        r#"{"jsonrpc":"2.0","method":"agent/info","id":"123","ID":1}"#,
        r#"{"jsonrpc":"2.0","method":"agent/info","id":1e0}"#,
        r#"{"jsonrpc":"2.0","method":"agent/info","id":-0}"#,
        r#"{"jsonrpc":"2.0","method":"agent/info","id":9223372036854775808}"#,
        r#"{"jsonrpc":false,"method":"agent/info","id":1}"#,
        "null",
        "[]",
        "false",
        "not json",
        r#"{"jsonrpc":"1.0","id":37,"method":"agent/info"}"#,
        r#"{"jsonrpc":"2.0","id":42,"method":""}"#,
        r#"{"jsonrpc":"2.0","id":43,"method":"stats/sessions"}"#,
        INFO,
    ].join("\n");
    let (result, rows) = run(input, Script::new(vec![])).await;
    result.unwrap();
    let expect = [
        (None, None),
        (None, None),
        (Some(i64::MIN), None),
        (None, Some(-32700)),
        (None, Some(-32700)),
        (None, None),
        (None, Some(-32700)),
        (None, Some(-32700)),
        (None, Some(-32600)),
        (None, Some(-32700)),
        (None, Some(-32700)),
        (None, Some(-32700)),
        (Some(37), Some(-32600)),
        (Some(42), Some(-32601)),
        (Some(43), Some(-32601)),
        (None, None),
    ];
    assert_eq!(rows.len(), expect.len());
    for (row, (id, error)) in rows.iter().zip(expect) {
        assert_eq!(row["jsonrpc"], "2.0");
        assert_eq!(row.get("id").map(|value| value.as_i64().unwrap()), id);
        assert_eq!(
            row.get("error")
                .map(|error| error["code"].as_i64().unwrap()),
            error
        );
        assert_eq!(row.get("result").is_some(), error.is_none());
    }
}

#[tokio::test]
async fn prompt_requires_a_nonempty_object_text_and_preserves_whitespace() {
    let input = [
        r#"{"jsonrpc":"2.0","method":"agent/prompt"}"#,
        r#"{"jsonrpc":"2.0","method":"agent/prompt","params":null}"#,
        r#"{"jsonrpc":"2.0","method":"agent/prompt","params":["text"]}"#,
        r#"{"jsonrpc":"2.0","method":"agent/prompt","params":{"text":false,"TEXT":"x"}}"#,
        r#"{"jsonrpc":"2.0","method":"agent/prompt","params":{"text":""}}"#,
        r#"{"jsonrpc":"2.0","method":"agent/prompt","params":{"text":"x","TEXT":""}}"#,
        r#"{"jsonrpc":"2.0","method":"agent/prompt","params":{"text":"x"},"PARAMS":null}"#,
        r#"{"jsonrpc":"2.0","id":9,"method":"agent/prompt","PARAMſ":{"text":"old","TEXT":"  ","Text":null}}"#,
    ].join("\n");
    let script = Script::new(vec![support::answer("hello world")]);
    let (result, rows) = run(input, script.clone()).await;
    result.unwrap();
    assert_eq!(rows.len(), 11);
    for row in &rows[..7] {
        assert_eq!(row["error"]["code"], -32602);
    }
    assert_eq!(
        &rows[7..],
        &[
            json!({"jsonrpc":"2.0","method":"agent/event","params":{"type":"turn_start"}}),
            json!({"jsonrpc":"2.0","method":"agent/event","params":{"type":"text_delta","delta":"hello world"}}),
            json!({"jsonrpc":"2.0","method":"agent/event","params":{
                "type":"turn_end","prompt_tokens":5,"completion_tokens":2,"cache_hit_tokens":5
            }}),
            json!({"jsonrpc":"2.0","id":9,"result":{
                "turns":1,"tool_calls":0,"prompt_tokens":5,"completion_tokens":2,"cache_hit_tokens":5
            }}),
        ]
    );
    let requests = script.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let user = &requests[0].messages.last().unwrap().content;
    assert_eq!(user.split_once("\n\n[Workflow:").unwrap().0, "  ");
}

#[tokio::test]
async fn frame_cap_counts_newline_and_rejects_a_full_buffer_without_lf() {
    const MAX: usize = 4 * 1024 * 1024;
    for (size, ending, accepted) in [
        (MAX, "\n", true),
        (MAX, "\r\n", true),
        (MAX - 1, "", true),
        (MAX, "", false),
        (MAX + 1, "\n", false),
        (MAX + 1, "\r\n", false),
    ] {
        let mut frame = INFO.to_owned();
        frame.push_str(&" ".repeat(size - ending.len() - frame.len()));
        frame.push_str(ending);
        let (result, rows) = run(frame, Script::new(vec![])).await;
        if accepted {
            result.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["result"]["version"], "0.9.0");
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert!(rows.is_empty());
        }
    }
}

#[tokio::test]
async fn write_failure_terminates_with_the_transport_error() {
    let (_source, cancel) = CancelSource::new();
    let rt = runtime(&cancel, &Script::new(vec![])).await;
    let (read, write) = tokio::io::duplex(128);
    drop(read);
    let err = StdioServer::new(&rt, None, false, false)
        .serve(Cursor::new(INFO), write, &cancel)
        .await
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
}

#[tokio::test]
async fn cancellation_interrupts_a_pending_read_or_write() {
    for input in [None, Some(INFO)] {
        let (source, cancel) = CancelSource::new();
        let rt = runtime(&cancel, &Script::new(vec![])).await;
        let (client, server) = tokio::io::duplex(8);
        let (read, write) = tokio::io::split(server);
        let mut rpc = StdioServer::new(&rt, None, false, false);
        let serve = async {
            match input {
                Some(line) => rpc.serve(Cursor::new(line), write, &cancel).await,
                None => rpc.serve(BufReader::new(read), write, &cancel).await,
            }
        };
        tokio::pin!(serve);
        tokio::select! {
            result = &mut serve => panic!("serve unexpectedly returned {result:?}"),
            () = tokio::task::yield_now() => source.cancel(),
        }
        let err = tokio::time::timeout(Duration::from_secs(1), serve)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        drop(client);
    }
}

#[tokio::test]
async fn repository_failure_is_an_internal_error_and_keeps_connection_open() {
    let (_source, cancel) = CancelSource::new();
    let rt = runtime(&cancel, &Script::new(vec![])).await;
    let not_a_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let store = Store::at(not_a_dir).unwrap();
    let mut output = Vec::new();
    StdioServer::new(&rt, Some(store), false, false)
        .serve(
            Cursor::new(format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"session/list"}}
{INFO}"#
            )),
            &mut output,
            &cancel,
        )
        .await
        .unwrap();
    let rows: Vec<Value> = std::str::from_utf8(&output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["error"]["code"], -32603);
    assert_eq!(rows[1]["result"]["version"], "0.9.0");
}

#[tokio::test]
async fn provider_failure_has_one_terminal_error_and_does_not_close_the_connection() {
    let input = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"agent/prompt","params":{{"text":"hi"}}}}
{INFO}"#
    );
    let (result, rows) = run(input, Script::new(vec![])).await;
    result.unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["params"]["type"], "turn_start");
    assert_eq!(rows[1]["id"], 3);
    assert_eq!(rows[1]["error"]["code"], -32603);
    assert_eq!(rows[2]["result"]["version"], "0.9.0");
}

#[tokio::test]
async fn flushes_each_response_while_the_client_keeps_input_open() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufWriter};

    let (_source, cancel) = CancelSource::new();
    let rt = runtime(&cancel, &Script::new(vec![])).await;
    let (client, server) = tokio::io::duplex(256);
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let (input, output) = tokio::io::split(server);
    let mut rpc = StdioServer::new(&rt, None, false, false);
    let session = rpc.serve(BufReader::new(input), BufWriter::new(output), &cancel);
    let exchange = async {
        for _ in 0..2 {
            write
                .write_all(format!("{INFO}\n").as_bytes())
                .await
                .unwrap();
            let line = lines.next_line().await.unwrap().unwrap();
            let row: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(row["result"]["version"], "0.9.0");
        }
        write.shutdown().await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(1), async {
        tokio::join!(session, exchange)
    })
    .await
    .unwrap();
    result.unwrap();
}
