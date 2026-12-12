// 测试辅助 bin：脚本驱动 MCP stdio 对端；产品构建/安装必须 --bin arbitrate。
use std::io::{BufRead, Write};

fn main() {
    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .expect("usage: mcp-mock <script.json> [--record-pid]");
    let script: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    if args.next().is_some_and(|arg| arg == "--record-pid") {
        let mut pids = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("server-pids.txt")
            .unwrap();
        writeln!(pids, "{}", std::process::id()).unwrap();
    }
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let req: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => {
                let err = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": serde_json::Value::Null,
                    "error": {"code": -32700, "message": "Parse error"}
                });
                if writeln!(stdout, "{err}").is_err() || stdout.flush().is_err() {
                    break;
                }
                continue;
            }
        };
        let Some(id) = req.get("id") else { continue }; // notification 不回包。
        let method = req["method"].as_str().unwrap_or("");
        let tool_name = req
            .get("params")
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str());
        let resp = if let Some(entry) = script.iter().find(|e| {
            e["match_method"].as_str() == Some(method)
                && match e.get("match_tool").and_then(|t| t.as_str()) {
                    Some(expected) => tool_name == Some(expected),
                    None => true,
                }
        }) {
            if entry["stall"].as_bool() == Some(true) {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(60));
                }
            }
            let mut resp = entry.get("respond").expect("脚本条目缺 respond").clone();
            assert!(resp.is_object(), "respond 必须为 JSON 对象");
            resp["id"] = id.clone();
            resp
        } else {
            serde_json::json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32601, "message":"Method not found"}})
        };
        if writeln!(stdout, "{resp}").is_err() || stdout.flush().is_err() {
            break;
        }
    }
}
